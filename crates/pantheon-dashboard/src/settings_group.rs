pub mod config {
    //! Form-based config editor for `config.toml`.
    //!
    //! The field list is auto-discovered, not hand-written: the live
    //! `config.toml` is parsed and flattened into dotted-path fields with
    //! inferred types. Validation reuses the real schema primitives from
    //! `pantheon_api::config_schema`:
    //! [`SecretRef::validate`](pantheon_api::config_schema::SecretRef) for
    //! `api_key` blocks (raw key values are rejected by design
    //! `config.toml` stores env-var *names* only).
    //!
    //! Writes are atomic (temp file + rename) and two-phase: without
    //! `confirm` the endpoint returns a name-only preview; with it, the
    //! change is applied and the applied diff is returned.

    use crate::util::{atomic_write, parent_of};
    use crate::{bad_json, body_json, err_json, json_ok, App};
    use pantheon_api::config_schema::SecretRef;
    use pantheon_gateway::http::{Request, Response};
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};
    use toml::Value;

    fn config_path(data_dir: &Path) -> PathBuf {
        data_dir.join("config.toml")
    }

    fn read_doc(data_dir: &Path) -> Result<(Value, String), Response> {
        let path = config_path(data_dir);
        // A fresh install has no config.toml yet. That is an empty
        // document, not an error: the first save (e.g. picking a
        // provider in the mobile app) creates the file.
        let raw = match std::fs::read_to_string(&path) {
            Ok(raw) => raw,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => {
                return Err(err_json(
                    404,
                    "CONFIG",
                    &format!("read {}: {e}", path.display()),
                ))
            }
        };
        let doc: Value = toml::from_str(&raw)
            .map_err(|e| err_json(400, "CONFIG", &format!("config.toml does not parse: {e}")))?;
        Ok((doc, raw))
    }

    /// Convert a parsed `toml::Value` into a `toml_edit` value, for
    /// format-preserving writes. Tables become inline tables: a leaf table
    /// (e.g. an `api_key` `{source, name}` ref) keeps its value, just not
    /// its section layout - the comments elsewhere in the file survive,
    /// which is what the old re-serialize path destroyed.
    fn edit_value(v: &Value) -> Result<toml_edit::Value, String> {
        match v {
            Value::String(s) => Ok(toml_edit::Value::from(s.as_str())),
            Value::Integer(i) => Ok(toml_edit::Value::from(*i)),
            Value::Float(f) => Ok(toml_edit::Value::from(*f)),
            Value::Boolean(b) => Ok(toml_edit::Value::from(*b)),
            Value::Datetime(dt) => dt
                .to_string()
                .parse::<toml_edit::Datetime>()
                .map(toml_edit::Value::from)
                .map_err(|e| format!("datetime does not round-trip: {e}")),
            Value::Array(items) => {
                let mut a = toml_edit::Array::new();
                for item in items {
                    a.push(edit_value(item)?);
                }
                Ok(toml_edit::Value::Array(a))
            }
            Value::Table(t) => {
                let mut inline = toml_edit::InlineTable::new();
                for (k, child) in t {
                    inline.insert(k, edit_value(child)?);
                }
                Ok(toml_edit::Value::InlineTable(inline))
            }
        }
    }

    /// Set one dotted path inside a `toml_edit` table, creating intermediate
    /// tables as needed. A non-table on the path is an error (the caller
    /// already validated against the parsed document, so this only fires
    /// when the format-preserving view disagrees with it).
    fn set_path_like(
        table: &mut dyn toml_edit::TableLike,
        parts: &[&str],
        mut value: toml_edit::Item,
    ) -> Result<(), String> {
        if parts.len() == 1 {
            // Replace in place when the key already exists: `insert`
            // replaces the key (and its decor), which drops a comment
            // sitting directly above the line - most visibly a comment
            // above a dotted key (`# note\nnightly.enabled = false`),
            // which toml_edit re-encodes without the outer key's decor.
            // A fresh key still goes through `insert`. Replacing the
            // item wholesale still drops the old VALUE's decor, which is
            // where a trailing comment lives (`enabled = false # note`):
            // copy it onto the replacement for scalar-to-scalar edits,
            // the same rule `set_in_table` uses.
            if let Some(item) = table.get_mut(parts[0]) {
                if let (toml_edit::Item::Value(old), toml_edit::Item::Value(new)) =
                    (&*item, &mut value)
                {
                    let decor = old.decor().clone();
                    *new.decor_mut() = decor;
                }
                *item = value;
            } else {
                table.insert(parts[0], value);
            }
            return Ok(());
        }
        let child = table
            .entry(parts[0])
            .or_insert_with(|| toml_edit::Item::Table(toml_edit::Table::new()));
        let next = child
            .as_table_like_mut()
            .ok_or_else(|| format!("'{}' is not a table", parts[0]))?;
        set_path_like(next, &parts[1..], value)
    }

    /// Apply dotted-path changes to the raw TOML text in place, preserving
    /// comments, blank lines, and key order everywhere else. This is what
    /// `PUT /api/config` writes; the old `toml::to_string_pretty` rewrite
    /// silently deleted every comment in the file on each save.
    pub(crate) fn apply_edits_preserving(
        raw: &str,
        changes: &BTreeMap<String, Value>,
    ) -> Result<String, String> {
        let mut doc: toml_edit::DocumentMut = raw
            .parse()
            .map_err(|e| format!("config.toml does not parse for edit: {e}"))?;
        for (path, new) in changes {
            let parts: Vec<&str> = path.split('.').collect();
            if parts.iter().any(|p| p.is_empty()) {
                return Err(format!("'{path}' is not a valid dotted path"));
            }
            let value = toml_edit::Item::Value(edit_value(new)?);
            let root = doc.as_table_mut() as &mut dyn toml_edit::TableLike;
            set_path_like(root, &parts, value)?;
        }
        let text = doc.to_string();
        // Verify the edit actually landed: the output must parse, and
        // every changed path must read back as the new value. toml_edit
        // keeps dotted keys (`nightly.enabled = true`) in a form the
        // section-walking edit cannot see, so editing under such a key
        // would otherwise append a second section and write a
        // duplicate-key file. A failed verification is an Err, and every
        // caller falls back to the (comment-losing but valid)
        // re-serialization instead of writing a corrupt document.
        if !verify_edits(&text, changes) {
            return Err("format-preserving edit did not land; refusing to write it".to_string());
        }
        Ok(text)
    }

    /// The output of a preserving edit must parse, with every changed
    /// path reading back as the new value (see [`apply_edits_preserving`]
    /// for why this check exists).
    fn verify_edits(text: &str, changes: &BTreeMap<String, Value>) -> bool {
        let Ok(doc) = toml::from_str::<Value>(text) else {
            return false;
        };
        changes
            .iter()
            .all(|(path, new)| get_path(&doc, path) == Some(new))
    }

    /// Remove one dotted path from a `toml_edit` table. Returns false when
    /// the path was absent (the caller already 404'd that case against the
    /// parsed document, so false here only fires on a view disagreement).
    fn remove_path_like(
        table: &mut dyn toml_edit::TableLike,
        parts: &[&str],
    ) -> Result<bool, String> {
        if parts.len() == 1 {
            return Ok(table.remove(parts[0]).is_some());
        }
        let Some(child) = table.get_mut(parts[0]) else {
            return Ok(false);
        };
        let Some(next) = child.as_table_like_mut() else {
            return Err(format!("'{}' is not a table", parts[0]));
        };
        remove_path_like(next, &parts[1..])
    }

    /// Find the table at a dotted prefix inside the document, if it exists
    /// and is a table.
    fn table_at_mut<'d>(
        doc: &'d mut toml_edit::DocumentMut,
        parts: &[&str],
    ) -> Option<&'d mut dyn toml_edit::TableLike> {
        let mut cur: &mut dyn toml_edit::TableLike =
            doc.as_table_mut() as &mut dyn toml_edit::TableLike;
        for part in parts {
            let child = cur.get_mut(part)?;
            cur = child.as_table_like_mut()?;
        }
        Some(cur)
    }

    /// Remove dotted paths from the raw TOML text in place, pruning
    /// tables left empty, and preserving comments elsewhere - the
    /// format-preserving counterpart of [`remove_paths`]'s rewrite.
    pub(crate) fn remove_preserving(raw: &str, paths: &[&str]) -> Result<String, String> {
        let mut doc: toml_edit::DocumentMut = raw
            .parse()
            .map_err(|e| format!("config.toml does not parse for edit: {e}"))?;
        for path in paths {
            let parts: Vec<&str> = path.split('.').collect();
            if parts.iter().any(|p| p.is_empty()) {
                return Err(format!("'{path}' is not a valid dotted path"));
            }
            let root = doc.as_table_mut() as &mut dyn toml_edit::TableLike;
            remove_path_like(root, &parts)?;
            // Prune parents left empty, longest prefix first.
            for len in (1..parts.len()).rev() {
                let parent_parts = &parts[..len - 1];
                let empty = match table_at_mut(&mut doc, &parts[..len]) {
                    Some(t) => t.is_empty(),
                    None => false,
                };
                if !empty {
                    break;
                }
                let leaf = parts[len - 1];
                if parent_parts.is_empty() {
                    doc.as_table_mut().remove(leaf);
                } else if let Some(parent) = table_at_mut(&mut doc, parent_parts) {
                    parent.remove(leaf);
                }
            }
        }
        let text = doc.to_string();
        // Same landing check as the edit path: the output must parse, with
        // every removed path gone. Otherwise the caller falls back to the
        // re-serialization instead of writing a corrupt document.
        let Ok(out) = toml::from_str::<Value>(&text) else {
            return Err("format-preserving removal did not land; refusing to write it".to_string());
        };
        if paths.iter().any(|p| get_path(&out, p).is_some()) {
            return Err("format-preserving removal did not land; refusing to write it".to_string());
        }
        Ok(text)
    }

    /// Segment-wise change between two parsed documents, for the
    /// format-preserving rewrite of a whole document (used by MCP config
    /// writes, which compute their new document as a `toml::Value` and
    /// then need it landed on the raw text without losing comments).
    /// Segments are literal keys - never re-joined into dotted strings -
    /// because a server name may itself contain dots.
    enum DocChange {
        Set(Vec<String>, Value),
        Remove(Vec<String>),
    }

    fn diff_docs(prefix: &mut Vec<String>, old: &Value, new: &Value, out: &mut Vec<DocChange>) {
        match (old, new) {
            (Value::Table(o), Value::Table(n)) => {
                for (k, nv) in n {
                    match o.get(k) {
                        Some(ov) => {
                            prefix.push(k.clone());
                            diff_docs(prefix, ov, nv, out);
                            prefix.pop();
                        }
                        None => {
                            prefix.push(k.clone());
                            collect_sets(prefix, nv, out);
                            prefix.pop();
                        }
                    }
                }
                for k in o.keys() {
                    if !n.contains_key(k) {
                        prefix.push(k.clone());
                        out.push(DocChange::Remove(prefix.clone()));
                        prefix.pop();
                    }
                }
            }
            _ if old != new => out.push(DocChange::Set(prefix.clone(), new.clone())),
            _ => {}
        }
    }

    /// A whole new subtree becomes one `Set` per leaf, so intermediate
    /// tables are created as sections by [`set_path_like`] instead of
    /// landing as one inline table. An empty new table has no leaves, so
    /// it gets an explicit (empty, inline) set.
    fn collect_sets(prefix: &mut Vec<String>, v: &Value, out: &mut Vec<DocChange>) {
        match v {
            Value::Table(t) => {
                for (k, child) in t {
                    prefix.push(k.clone());
                    collect_sets(prefix, child, out);
                    prefix.pop();
                }
                if t.is_empty() {
                    out.push(DocChange::Set(
                        prefix.clone(),
                        Value::Table(Default::default()),
                    ));
                }
            }
            _ => out.push(DocChange::Set(prefix.clone(), v.clone())),
        }
    }

    /// Read a parsed document by literal segments.
    fn get_segments<'v>(mut cur: &'v Value, parts: &[String]) -> Option<&'v Value> {
        for part in parts {
            cur = cur.as_table()?.get(part)?;
        }
        Some(cur)
    }

    /// Land a whole new parsed document onto the raw TOML text, editing
    /// only what changed: comments, blank lines, and key order elsewhere
    /// survive, and keys are literal segments (so a server name containing
    /// dots is one key, not a path). Returns `Err` on any shape the
    /// segment writer cannot land, so the caller can fall back to the
    /// valid re-serialization instead of writing a corrupt document.
    pub(crate) fn write_doc_preserving(
        raw: &str,
        old: &Value,
        new: &Value,
    ) -> Result<String, String> {
        let mut changes = Vec::new();
        diff_docs(&mut Vec::new(), old, new, &mut changes);
        let mut doc: toml_edit::DocumentMut = raw
            .parse()
            .map_err(|e| format!("config.toml does not parse for edit: {e}"))?;
        for change in &changes {
            match change {
                DocChange::Set(parts, value) => {
                    let refs: Vec<&str> = parts.iter().map(String::as_str).collect();
                    let root = doc.as_table_mut() as &mut dyn toml_edit::TableLike;
                    set_path_like(root, &refs, toml_edit::Item::Value(edit_value(value)?))?;
                }
                DocChange::Remove(parts) => {
                    let refs: Vec<&str> = parts.iter().map(String::as_str).collect();
                    let root = doc.as_table_mut() as &mut dyn toml_edit::TableLike;
                    remove_path_like(root, &refs)?;
                    // Prune parents left empty, longest prefix first.
                    for len in (1..refs.len()).rev() {
                        let empty = match table_at_mut(&mut doc, &refs[..len]) {
                            Some(t) => t.is_empty(),
                            None => false,
                        };
                        if !empty {
                            break;
                        }
                        let leaf = refs[len - 1];
                        if len == 1 {
                            doc.as_table_mut().remove(leaf);
                        } else if let Some(parent) = table_at_mut(&mut doc, &refs[..len - 1]) {
                            parent.remove(leaf);
                        }
                    }
                }
            }
        }
        let text = doc.to_string();
        let Ok(out) = toml::from_str::<Value>(&text) else {
            return Err(
                "format-preserving document write did not land; refusing to write it".to_string(),
            );
        };
        for change in &changes {
            match change {
                DocChange::Set(parts, value) => {
                    if get_segments(&out, parts) != Some(value) {
                        return Err(
                            "format-preserving document write did not land; refusing to write it"
                                .to_string(),
                        );
                    }
                }
                DocChange::Remove(parts) => {
                    if get_segments(&out, parts).is_some() {
                        return Err(
                            "format-preserving document write did not land; refusing to write it"
                                .to_string(),
                        );
                    }
                }
            }
        }
        Ok(text)
    }

    fn type_of(v: &Value) -> &'static str {
        match v {
            Value::String(_) => "string",
            Value::Integer(_) => "integer",
            Value::Float(_) => "float",
            Value::Boolean(_) => "bool",
            Value::Datetime(_) => "datetime",
            Value::Array(_) => "array",
            Value::Table(_) => "table",
        }
    }

    /// Dotted paths that carry secrets. The secret-bearing slots in
    /// `config.toml` are the `api_key` tables (provider/API keys, validated
    /// through [`SecretRef`](pantheon_api::config_schema::SecretRef)) and the
    /// TUI's `api_key_secret` env-name fields. A `{source, name}` table
    /// anywhere else is an ordinary table, not a secret reference.
    fn is_secret_path(path: &str) -> bool {
        path == "api_key"
            || path.ends_with(".api_key")
            || path == "api_key_secret"
            || path.ends_with(".api_key_secret")
    }

    /// A `{source, name}` table is a secret reference - but only where the
    /// schema expects a secret (see [`is_secret_path`]). Anywhere else (a
    /// backup block, a plugin manifest table, ...) it is flattened like a
    /// normal table, so a legitimate plain table can never be swallowed by
    /// the secret machinery. Malformed refs at secret paths (wrong keys,
    /// non-string values, unknown `source`) still fail validation downstream
    /// via [`SecretRef::validate`](pantheon_api::config_schema::SecretRef).
    fn is_secret_ref(path: &str, v: &Value) -> bool {
        if !is_secret_path(path) {
            return false;
        }
        match v {
            Value::Table(t) => t.len() == 2 && t.contains_key("source") && t.contains_key("name"),
            _ => false,
        }
    }

    fn secret_ref_of(v: &Value) -> Option<SecretRef> {
        let t = v.as_table()?;
        Some(SecretRef {
            source: t.get("source")?.as_str()?.to_string(),
            name: t.get("name")?.as_str()?.to_string(),
        })
    }

    /// Flatten a TOML document into dotted paths. Secret-ref tables stay
    /// whole (they validate as a unit); other tables recurse.
    fn flatten(prefix: &str, v: &Value, out: &mut BTreeMap<String, Value>) {
        match v {
            Value::Table(t) if !is_secret_ref(prefix, v) => {
                for (k, child) in t {
                    let path = if prefix.is_empty() {
                        k.clone()
                    } else {
                        format!("{prefix}.{k}")
                    };
                    flatten(&path, child, out);
                }
            }
            _ => {
                out.insert(prefix.to_string(), v.clone());
            }
        }
    }

    fn json_to_toml(v: &serde_json::Value) -> Result<Value, String> {
        match v {
            serde_json::Value::Null => Err("null is not a valid config value".to_string()),
            serde_json::Value::Bool(b) => Ok(Value::Boolean(*b)),
            serde_json::Value::Number(n) => {
                if let Some(i) = n.as_i64() {
                    Ok(Value::Integer(i))
                } else if let Some(f) = n.as_f64() {
                    Ok(Value::Float(f))
                } else {
                    Err("number out of range".to_string())
                }
            }
            serde_json::Value::String(s) => Ok(Value::String(s.clone())),
            serde_json::Value::Array(a) => Ok(Value::Array(
                a.iter().map(json_to_toml).collect::<Result<Vec<_>, _>>()?,
            )),
            serde_json::Value::Object(o) => {
                let mut m = toml::map::Map::new();
                for (k, val) in o {
                    m.insert(k.clone(), json_to_toml(val)?);
                }
                Ok(Value::Table(m))
            }
        }
    }

    /// Lenient coercion for values that arrive as strings but target a
    /// non-string field: `"true"`/`"false"` (any case, surrounding
    /// whitespace tolerated) for bool fields, ISO-8601 for datetime fields.
    /// The dashboard's bool `<select>` posts strings, and hand-driven API
    /// callers do too - rejecting them with a type error made every bool
    /// unsavable (TOP-10 #4). Real JSON bools pass through untouched; a
    /// string that does not parse is left alone so `validate_change`
    /// reports the type mismatch as before.
    fn coerce_lax(schema: &BTreeMap<String, Value>, path: &str, new: &mut Value) {
        let want = schema.get(path).map(type_of);
        if let (Some(w), Value::String(s)) = (want, &*new) {
            match w {
                "bool" => match s.trim().to_ascii_lowercase().as_str() {
                    "true" => *new = Value::Boolean(true),
                    "false" => *new = Value::Boolean(false),
                    _ => {}
                },
                "datetime" => {
                    if let Ok(dt) = s.trim().parse::<toml_datetime::Datetime>() {
                        *new = Value::Datetime(dt);
                    }
                }
                _ => {}
            }
        }
    }

    /// Read one dotted path out of a TOML document.
    fn get_path<'a>(v: &'a Value, path: &str) -> Option<&'a Value> {
        let mut cur = v;
        for part in path.split('.') {
            cur = cur.as_table()?.get(part)?;
        }
        Some(cur)
    }

    /// Does the typed [`pantheon_api::config::Config`] document know this
    /// dotted path? Probes by building a minimal TOML doc holding just the
    /// new key, parsing it as `Config`, and serializing back: keys the
    /// document type does not declare are silently dropped by the
    /// round-trip - exactly the "written then ignored" defect this gates
    /// (D-2). Dynamic namespaces (`agents.<name>`, `plugins.<name>`,
    /// `custom_providers.<name>`, `mcp.servers.<name>`,
    /// `gateway.channels.<name>` - the `HashMap<String, _>` fields of the
    /// document type) round-trip fine, so new entries there stay allowed.
    /// A parse failure means the key is known but the value has the wrong
    /// shape - reported as-is, which doubles as type validation for new
    /// keys. Read-only use of the pantheon-api types; pantheon-api itself
    /// is untouched.
    fn key_known_to_config(path: &str, new: &Value) -> Result<bool, String> {
        let mut probe = Value::Table(toml::map::Map::new());
        match parent_of(&mut probe, path) {
            Ok((table, leaf)) => {
                table.insert(leaf, new.clone());
            }
            Err(e) => return Err(format!("'{path}': {e}")),
        }
        let text = toml::to_string(&probe).map_err(|e| format!("'{path}': {e}"))?;
        let typed: pantheon_api::config::Config =
            toml::from_str(&text).map_err(|e| format!("'{path}' rejected: {e}"))?;
        let back = toml::Value::try_from(&typed).map_err(|e| format!("'{path}': {e}"))?;
        Ok(get_path(&back, path).is_some())
    }

    /// Validate one proposed change against the schema flattened from the
    /// current document.
    fn validate_change(
        schema: &BTreeMap<String, Value>,
        path: &str,
        new: &Value,
    ) -> Result<(), String> {
        // Secret-bearing paths validate as a unit: the value must be a
        // well-formed {source, name} reference - a raw secret can never be
        // smuggled in as a plain string, and an unknown `source` is rejected
        // by SecretRef::validate. Shape-only, by design: the typed document
        // types several `*_secret` slots as plain strings, so the round-trip
        // probe below cannot judge them - the ref shape is the check.
        if is_secret_path(path) {
            let r = secret_ref_of(new).ok_or_else(|| {
                format!("'{path}' must be {{source = \"env\", name = \"ENV_VAR\"}}")
            })?;
            return r.validate();
        }
        if let Some(current) = schema.get(path) {
            let (want, got) = (type_of(current), type_of(new));
            if want != got {
                return Err(format!("'{path}' must be {want}, got {got}"));
            }
            return Ok(());
        }
        // New path: the value still cannot be a raw secret smuggled in as a
        // plain string under an api_key-ish name.
        if path.ends_with("api_key") || path.ends_with("api_key.name") {
            return Err(format!(
                "'{path}' is new: add api_key blocks as {{source = \"env\", name = \"ENV_VAR\"}}"
            ));
        }
        // New path: explicit writes reject unknown keys (D-2). The probe
        // consults the canonical document type, so sparse on-disk docs stay
        // writable (a missing-but-known section like `[nightly]` is fine)
        // while `budget.bogus_key` 400s naming the key instead of being
        // written and silently ignored. (Loads only warn - see the
        // pantheon-api load-time unknown-key warnings; consistent policy:
        // explicit writes reject, loads warn.)
        match key_known_to_config(path, new) {
            Ok(true) => Ok(()),
            Ok(false) => Err(format!("unknown config key '{path}'")),
            Err(e) => Err(e),
        }
    }

    /// Is a dotted JSON path secret-bearing? Leaf names that carry secret
    /// material, plus MCP server `env` tables (literal env values for a
    /// spawned server, which are secrets in practice, not references).
    fn is_redact_path(path: &str) -> bool {
        let leaf = path.rsplit('.').next().unwrap_or(path);
        leaf == "token_secret"
            || leaf == "api_key"
            || leaf == "api_key_secret"
            || leaf.contains("secret")
            || leaf.contains("token")
            || (path.starts_with("mcp.servers.") && path.contains(".env."))
    }

    /// Redact secret-bearing leaves in a JSON view of the config, in place.
    fn redact_values(path: &str, v: &mut serde_json::Value) {
        match v {
            serde_json::Value::Object(map) => {
                for (k, child) in map.iter_mut() {
                    let child_path = if path.is_empty() {
                        k.clone()
                    } else {
                        format!("{path}.{k}")
                    };
                    if is_redact_path(&child_path) && !child.is_object() && !child.is_array() {
                        *child = serde_json::Value::String("[redacted]".to_string());
                    } else {
                        redact_values(&child_path, child);
                    }
                }
            }
            serde_json::Value::Array(items) => {
                for item in items {
                    redact_values(path, item);
                }
            }
            _ => {}
        }
    }

    /// `GET /api/config`: the document as JSON plus the raw TOML.
    ///
    /// Inside the token boundary that is acceptable on loopback, but a
    /// token holder on a non-loopback bind is a much wider blast radius:
    /// when bound non-loopback, secret leaves are redacted and the raw
    /// TOML (which cannot be reliably redacted as free text) is omitted.
    pub fn get(app: &App) -> Response {
        let (doc, raw) = match read_doc(&app.data_dir) {
            Ok(d) => d,
            Err(r) => return r,
        };
        let mut values = serde_json::to_value(&doc).unwrap_or(serde_json::Value::Null);
        if app.bind_all {
            redact_values("", &mut values);
            return json_ok(serde_json::json!({
                "path": config_path(&app.data_dir).display().to_string(),
                "values": values,
                "raw": serde_json::Value::Null,
                "raw_omitted": "bound to a non-loopback address; raw TOML omitted because it may contain secrets (read the file locally instead)",
            }));
        }
        json_ok(serde_json::json!({
            "path": config_path(&app.data_dir).display().to_string(),
            "values": values,
            "raw": raw,
        }))
    }

    /// `GET /api/config/schema`: the full config surface, not just the
    /// keys the operator already set. Three sources merge, in order:
    /// the typed `Config` defaults (serde fills every absent key),
    /// the defaults registry (descriptions, plus keys like
    /// `server.port` that live outside the typed struct), and the
    /// current `config.toml` values on top (`set: true`).
    pub fn schema(app: &App) -> Response {
        let (doc, _) = match read_doc(&app.data_dir) {
            Ok(d) => d,
            Err(r) => return r,
        };
        // path -> (type, default, description)
        let mut known: BTreeMap<String, (String, serde_json::Value, Option<String>)> =
            BTreeMap::new();
        // Every `[section]` in `Config`, seeded empty so serde defaults
        // materialize: an absent section serializes to nothing, which is
        // how the old schema ended up listing only keys already set.
        const SECTIONS: &[&str] = &[
            "model",
            "judge",
            "embeddings",
            "search_synthesis",
            "vision",
            "image",
            "video",
            "scheduled",
            "mcp_synthesis",
            "extraction",
            "rerank",
            "planner",
            "repair",
            "verify",
            "swarm",
            "runtime",
            "terminal",
            "delegation",
            "compression",
            "title_gen",
            "reflect",
            "consolidation",
            "nightly",
            "stt",
            "tts",
            "voice",
            "limits",
            "auth",
            "memory",
            "server",
            "secrets",
            "retention",
            "temporal",
            "budget",
            "loops",
            "goal",
            "browser",
            "gateway",
            "computer_use",
            "egress",
            "admin",
            "routing",
            "websearch",
            "tools",
            "formatters",
            "skill_deps",
            "mcp",
            "tui",
        ];
        // Per section: one section with a required field must not sink
        // the whole surface.
        for section in SECTIONS {
            let mut seed = toml::map::Map::new();
            seed.insert(section.to_string(), Value::Table(toml::map::Map::new()));
            let Ok(typed) = <pantheon_api::config::Config as serde::Deserialize>::deserialize(
                Value::Table(seed),
            ) else {
                continue;
            };
            if let Ok(serialized) = serde_json::to_value(&typed) {
                // Flatten the JSON directly: converting back to TOML
                // fails on the nulls unset Option fields serialize to.
                fn flatten_json(
                    prefix: &str,
                    v: &serde_json::Value,
                    out: &mut BTreeMap<String, serde_json::Value>,
                ) {
                    match v {
                        serde_json::Value::Object(map) if !map.is_empty() => {
                            for (k, child) in map {
                                let path = if prefix.is_empty() {
                                    k.clone()
                                } else {
                                    format!("{prefix}.{k}")
                                };
                                flatten_json(&path, child, out);
                            }
                        }
                        serde_json::Value::Null => {}
                        _ => {
                            out.insert(prefix.to_string(), v.clone());
                        }
                    }
                }
                let mut flat = BTreeMap::new();
                flatten_json("", &serialized, &mut flat);
                for (path, v) in flat {
                    if path.is_empty() || !path.contains('.') {
                        continue;
                    }
                    let ty = match &v {
                        serde_json::Value::String(_) => "string",
                        serde_json::Value::Bool(_) => "bool",
                        serde_json::Value::Number(n) if n.is_i64() || n.is_u64() => "integer",
                        serde_json::Value::Number(_) => "float",
                        serde_json::Value::Array(_) => "array",
                        _ => "table",
                    };
                    known.insert(path, (ty.to_string(), v, None));
                }
            }
        }
        for spec in pantheon_api::defaults::REGISTRY {
            // Registry default wins over the typed struct's zero value
            // (server.port deserializes to 0; the real default is 18789).
            let parsed: Value = toml::from_str(&format!("v = {}", spec.built_in))
                .ok()
                .and_then(|d: Value| d.get("v").cloned())
                .unwrap_or_else(|| Value::String(spec.built_in.to_string()));
            let entry = known
                .entry(spec.key.to_string())
                .or_insert_with(|| (type_of(&parsed).to_string(), serde_json::Value::Null, None));
            entry.0 = type_of(&parsed).to_string();
            entry.1 = serde_json::to_value(&parsed).unwrap_or(serde_json::Value::Null);
            entry.2 = Some(spec.description.to_string());
        }
        let mut current = BTreeMap::new();
        flatten("", &doc, &mut current);
        for (path, v) in &current {
            known.entry(path.clone()).or_insert_with(|| {
                (
                    if is_secret_ref(path, v) {
                        "secret_ref".to_string()
                    } else {
                        type_of(v).to_string()
                    },
                    serde_json::Value::Null,
                    None,
                )
            });
        }
        let fields: Vec<serde_json::Value> = known
            .iter()
            .map(|(path, (ty, default, description))| {
                let set_value = current.get(path);
                serde_json::json!({
                    "path": path,
                    "type": ty,
                    "value": set_value
                        .map(|v| serde_json::to_value(v).unwrap_or(serde_json::Value::Null))
                        .unwrap_or_else(|| default.clone()),
                    "default": default,
                    "description": description,
                    "set": set_value.is_some(),
                })
            })
            .collect();
        json_ok(serde_json::json!({"fields": fields}))
    }

    /// Top-level config sections whose values are read once at process
    /// startup, so a change only takes effect after a restart. Everything
    /// else applies live to new turns/sessions. `[stt]`/`[tts]`/`[voice]` back
    /// long-lived voice pipelines that never re-read config, `[gateway]` backs the
    /// gateway process itself (channels, voice replies), `[server]` backs the listener
    /// (host/port), and `[swarm]` caps are baked into the orchestrator at startup.
    fn restart_scoped(top: &str) -> bool {
        matches!(
            top,
            "stt" | "tts" | "voice" | "gateway" | "server" | "swarm"
        )
    }

    /// Does a [`Config::validate`] problem name exactly one of the changed
    /// paths? Same prefix rule as the CLI's `config set` gate: a problem
    /// about an untouched key (e.g. a missing `[model]` section) must not
    /// veto an unrelated change, but a problem about the changed key does.
    fn problem_names_changed(problem: &str, changed: &[String]) -> bool {
        changed.iter().any(|key| {
            problem == key
                || problem.starts_with(&format!("{key} "))
                || problem.starts_with(&format!("{key}:"))
                || problem.starts_with(&format!("{key}."))
        })
    }

    /// Sorted, deduplicated top-level sections among `changed` that need a
    /// restart to take effect (see [`restart_scoped`]).
    fn restart_required_for<'a>(changed: impl Iterator<Item = &'a String>) -> Vec<String> {
        let mut out: Vec<String> = changed
            .map(|p| p.split('.').next().unwrap_or("").to_string())
            .filter(|t| restart_scoped(t))
            .collect();
        out.sort();
        out.dedup();
        out
    }

    /// Create the home directory of every `[agents.<name>]` table the saved
    /// document declares, so a new agent starts with its own folder (config,
    /// `.env`, skills, plugins, platforms, sessions, workspace) instead of
    /// borrowing the shared one on first run. Best effort: a filesystem
    /// failure is reported and never fails the config write that succeeded.
    fn ensure_profile_homes(data_dir: &Path, doc: &Value) {
        let base = pantheon_api::profile_home::base_of(data_dir);
        let Some(agents) = doc.get("agents").and_then(|v| v.as_table()) else {
            return;
        };
        for name in agents.keys() {
            if !pantheon_api::profile_home::valid_name(name) {
                continue;
            }
            if let Err(e) = pantheon_api::profile_home::Layout::for_profile(&base, name).ensure() {
                eprintln!(
                    "pantheon: warning: could not create the profile home for '{name}': {e}"
                );
            }
        }
    }

    pub(crate) fn apply_changes(
        app: &App,
        changes: &BTreeMap<String, Value>,
        confirm: bool,
    ) -> Response {
        let (mut doc, raw) = match read_doc(&app.data_dir) {
            Ok(d) => d,
            Err(r) => return r,
        };
        let mut flat = BTreeMap::new();
        flatten("", &doc, &mut flat);
        // Lenient coercion before validation (bool "true"/"false" strings,
        // ISO-8601 datetime strings) - see `coerce_lax`.
        let mut changes: BTreeMap<String, Value> = changes.clone();
        for (path, new) in changes.iter_mut() {
            coerce_lax(&flat, path, new);
        }
        // Validate everything before touching anything.
        for (path, new) in &changes {
            if let Err(e) = validate_change(&flat, path, new) {
                return bad_json(&e);
            }
        }
        let names: Vec<String> = changes.keys().cloned().collect();
        let restart_required = restart_required_for(names.iter());
        if !confirm {
            return json_ok(serde_json::json!({
                "preview": true,
                "changes": names,
                "restart_required": restart_required,
                "note": "names only. Resubmit with confirm=true to apply",
            }));
        }
        for (path, new) in &changes {
            match parent_of(&mut doc, path) {
                Ok((table, leaf)) => {
                    table.insert(leaf, new.clone());
                }
                Err(e) => return bad_json(&e),
            }
        }
        // `validate_change` above checks shape and schema membership, but
        // never ran `Config::validate()`: a semantically bad value (bad
        // reasoning level, unparseable permission_mode, zero aux timeout)
        // was written and only surfaced later in doctor. Reject here when
        // validation implicates a changed key; nothing is written then.
        match <pantheon_api::config::Config as serde::Deserialize>::deserialize(doc.clone()) {
            Ok(typed) => {
                let problems: Vec<String> = typed
                    .validate()
                    .into_iter()
                    .filter(|p| problem_names_changed(p, &names))
                    .collect();
                if !problems.is_empty() {
                    return bad_json(&format!(
                        "config change rejected by validation: {}",
                        problems.join("; ")
                    ));
                }
            }
            Err(e) => {
                return bad_json(&format!(
                    "config change does not form a valid document: {e}"
                ))
            }
        }
        // Format-preserving write: the changes go into the raw text via
        // `toml_edit`, so comments, blank lines, and key order elsewhere
        // survive the save. Only a document `toml_edit` cannot parse (the
        // parsed view above accepted it, so this is pathological) falls
        // back to the re-serialized form, and says so in the response
        // instead of silently eating comments.
        let (text, comments_preserved) = match apply_edits_preserving(&raw, &changes) {
            Ok(t) => (t, true),
            Err(_) => (toml::to_string_pretty(&doc).unwrap_or_default(), false),
        };
        if let Err(e) = atomic_write(&config_path(&app.data_dir), &text) {
            return err_json(500, "CONFIG", &format!("write: {e}"));
        }
        ensure_profile_homes(&app.data_dir, &doc);
        let mut body = serde_json::json!({"ok": true, "changed": names, "restart_required": restart_required, "comments_preserved": comments_preserved});
        if !comments_preserved {
            body["note"] = serde_json::json!("config.toml was rewritten from its parsed form: comments are not preserved for this document (use `pantheon config set` for format-preserving edits)");
        }
        json_ok(body)
    }

    /// Remove whole tables (or leaves) at dotted `paths` through the same
    /// read-modify-atomic-write path [`apply_changes`] (and so `PUT
    /// /api/config`) uses: the doc is re-read, each path's leaf is removed
    /// from its parent table, now-empty parents are pruned so the file does
    /// not accumulate empty tables, and the result is atomically written.
    /// A path that does not exist is a 404; nothing is written unless every
    /// path was removed.
    pub(crate) fn remove_paths(app: &App, paths: &[&str]) -> Result<Vec<String>, Response> {
        let (mut doc, raw) = read_doc(&app.data_dir)?;
        let mut removed = Vec::with_capacity(paths.len());
        for path in paths {
            let (table, leaf) = match parent_of(&mut doc, path) {
                Ok(t) => t,
                Err(e) => return Err(bad_json(&e)),
            };
            if table.remove(&leaf).is_none() {
                return Err(err_json(
                    404,
                    "CONFIG",
                    &format!("no such config path '{path}'"),
                ));
            }
            prune_empty_parents(&mut doc, path);
            removed.push(path.to_string());
        }
        // Format-preserving removal, same policy as `apply_changes`: only a
        // document `toml_edit` cannot handle falls back to re-serialization.
        let text = remove_preserving(&raw, paths)
            .unwrap_or_else(|_| toml::to_string_pretty(&doc).unwrap_or_default());
        if let Err(e) = atomic_write(&config_path(&app.data_dir), &text) {
            return Err(err_json(500, "CONFIG", &format!("write: {e}")));
        }
        Ok(removed)
    }

    /// After a removal, drop parent tables that became empty (mirrors the
    /// pruning `DELETE /api/mcp/servers/:name` does for `[mcp.servers]`).
    fn prune_empty_parents(doc: &mut Value, path: &str) {
        let parts: Vec<&str> = path.split('.').collect();
        let mut prefix: Vec<&str> = parts[..parts.len().saturating_sub(1)].to_vec();
        while let Some(last) = prefix.pop() {
            let parent = prefix.iter().fold(doc.as_table_mut(), |acc, p| {
                acc.and_then(|t| t.get_mut(*p))
                    .and_then(|v| v.as_table_mut())
            });
            let Some(parent) = parent else { break };
            let empty = parent
                .get(last)
                .and_then(|v| v.as_table())
                .map(|t| t.is_empty())
                .unwrap_or(false);
            if !empty {
                break;
            }
            parent.remove(last);
        }
    }

    /// `PUT /api/config`: `{changes: {path: value}, confirm?: bool}`.
    pub fn put(app: &App, req: &Request) -> Response {
        let body = match body_json(req) {
            Ok(v) => v,
            Err(r) => return r,
        };
        let confirm = body
            .get("confirm")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let obj = match body.get("changes").and_then(|v| v.as_object()) {
            Some(o) => o,
            None => return bad_json("body must be {changes: {path: value}, confirm?}"),
        };
        if obj.is_empty() {
            return bad_json("no changes supplied");
        }
        let mut changes = BTreeMap::new();
        for (path, val) in obj {
            match json_to_toml(val) {
                Ok(t) => {
                    changes.insert(path.clone(), t);
                }
                Err(e) => return bad_json(&format!("'{path}': {e}")),
            }
        }
        apply_changes(app, &changes, confirm)
    }

    /// `GET /api/config/export`: download the raw TOML.
    ///
    /// Refused when bound non-loopback: raw TOML cannot be reliably
    /// redacted as free text (literal MCP env secrets, api keys), and the
    /// token is the only boundary there. Read the file locally instead.
    pub fn export(app: &App) -> Response {
        if app.bind_all {
            return err_json(
                403,
                "CONFIG",
                "config export is disabled when bound to a non-loopback address: raw TOML may contain secrets; read config.toml locally instead",
            );
        }
        let path = config_path(&app.data_dir);
        match std::fs::read(&path) {
            Ok(bytes) => Response::download("config.toml", "text/plain; charset=utf-8", bytes),
            Err(e) => err_json(404, "CONFIG", &format!("read {}: {e}", path.display())),
        }
    }

    /// `POST /api/config/import`: `{toml: "...", confirm?: bool}`. The whole
    /// document is validated leaf-by-leaf against the current schema before
    /// anything is written; unknown keys are rejected (same explicit-write
    /// policy as `PUT /api/config` - dynamic namespaces like `[agents.<name>]`
    /// stay writable). On top of the leaf checks, the incoming TOML is parsed
    /// through the shared [`pantheon_api::config::Config`] document - a shape
    /// the document type rejects is rejected here - and
    /// [`Config::validate`](pantheon_api::config::Config::validate) problems
    /// are returned as warnings.
    pub fn import(app: &App, req: &Request) -> Response {
        let body = match body_json(req) {
            Ok(v) => v,
            Err(r) => return r,
        };
        let confirm = body
            .get("confirm")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let text = match body.get("toml").and_then(|v| v.as_str()) {
            Some(t) => t,
            None => return bad_json("body must be {toml: \"...\", confirm?}"),
        };
        let new_doc: Value = match toml::from_str(text) {
            Ok(d) => d,
            Err(e) => return bad_json(&format!("TOML does not parse: {e}")),
        };
        // The import must describe a real `config.toml`, not just well-formed
        // TOML: parse it through the shared config document. A shape the
        // document type rejects is rejected here, with the document's error.
        let typed: pantheon_api::config::Config = match toml::from_str(text) {
            Ok(c) => c,
            Err(e) => {
                return bad_json(&format!(
                    "import rejected: not a valid config document: {e}"
                ));
            }
        };
        // Doctor-level problems (empty provider, bad reasoning level, unknown agent
        // table) are rejections on confirm. The preview reports them as warnings so the
        // caller can fix before committing. Import replaces the whole document, so
        // unlike PUT's per-key gate the full validation result applies.
        let doc_warnings = typed.validate();
        if confirm && !doc_warnings.is_empty() {
            return bad_json(&format!(
                "import rejected by validation: {}",
                doc_warnings.join("; ")
            ));
        }
        let (old_doc, _) = match read_doc(&app.data_dir) {
            Ok(d) => d,
            Err(r) => return r,
        };
        let mut old_flat = BTreeMap::new();
        flatten("", &old_doc, &mut old_flat);
        let mut new_flat = BTreeMap::new();
        flatten("", &new_doc, &mut new_flat);
        for (path, v) in &new_flat {
            if let Err(e) = validate_change(&old_flat, path, v) {
                return bad_json(&format!("import rejected at '{path}': {e}"));
            }
        }
        // Name-only diff preview.
        let mut changed: Vec<&String> = new_flat
            .keys()
            .filter(|k| old_flat.get(*k) != new_flat.get(*k))
            .collect();
        changed.extend(old_flat.keys().filter(|k| !new_flat.contains_key(*k)));
        changed.sort();
        changed.dedup();
        let restart_required = restart_required_for(changed.iter().copied());
        if !confirm {
            return json_ok(serde_json::json!({
                "preview": true,
                "changes": changed,
                "warnings": doc_warnings,
                "restart_required": restart_required,
                "note": "names only. Resubmit with confirm=true to apply",
            }));
        }
        // Write the submitted text verbatim, not a re-serialized document:
        // it parsed and validated above, and re-serializing would strip the
        // author's comments. (PUT merges changes into the existing document
        // through the same format-preserving edit, so it keeps comments too.)
        let out = text.to_string();
        if let Err(e) = atomic_write(&config_path(&app.data_dir), &out) {
            return err_json(500, "CONFIG", &format!("write: {e}"));
        }
        json_ok(
            serde_json::json!({"ok": true, "changed": changed, "warnings": doc_warnings, "restart_required": restart_required}),
        )
    }

    /// Every `(dotted_path, env_name)` secret reference in the config, for
    /// the Keys view's "used by" column. Parse-only; never resolves values.
    pub fn secret_ref_names(data_dir: &Path) -> Vec<(String, String)> {
        let Ok((doc, _)) = read_doc(data_dir) else {
            return Vec::new();
        };
        let mut flat = BTreeMap::new();
        flatten("", &doc, &mut flat);
        flat.iter()
            .filter_map(|(path, v)| {
                let r = secret_ref_of(v)?;
                Some((path.clone(), r.name))
            })
            .collect()
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::collections::HashMap;
        use std::sync::atomic::{AtomicU64, Ordering};

        static DIR_SEQ: AtomicU64 = AtomicU64::new(0);

        /// Saving a config that declares `[agents.<name>]` creates that
        /// profile's home, so a new agent does not start on the shared dir.
        #[test]
        fn a_new_profile_gets_its_home_created_on_save() {
            let (app, dir) = test_app();
            let doc: Value = toml::from_str(
                "[agents.medusa]\ndisplay_name = \"Medusa\"\n\n[agents.atlas]\ndisplay_name = \"Atlas\"\n",
            )
            .expect("doc");
            ensure_profile_homes(&app.data_dir, &doc);
            for name in ["medusa", "atlas"] {
                let home = dir.join("profiles").join(name);
                assert!(home.is_dir(), "{name} home must exist");
                for sub in ["skills", "plugins", "platforms", "sessions", "workspace"] {
                    assert!(
                        home.join(sub).is_dir(),
                        "{name} home must carry {sub}/"
                    );
                }
            }
            let _ = std::fs::remove_dir_all(&dir);
        }

        fn test_app() -> (crate::App, std::path::PathBuf) {
            let n = DIR_SEQ.fetch_add(1, Ordering::SeqCst);
            let dir = std::env::temp_dir().join(format!(
                "pantheon-dashboard-config-test-{}-{}",
                std::process::id(),
                n
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("create temp data dir");
            let app = crate::App {
                data_dir: dir.clone(),
                token: "test-token".to_string(),
                bind: "127.0.0.1".to_string(),
                bind_all: false,
                on_approval: None,
                send_locks: Default::default(),
                ui_action_locks: Default::default(),
                turn_children: Default::default(),
                swarm: crate::swarm::orchestrator_for(&dir),
                desktop: Default::default(),
            };
            (app, dir)
        }

        fn put_req(body: &str) -> pantheon_gateway::http::Request {
            pantheon_gateway::http::Request {
                method: "PUT".to_string(),
                path: "/api/config".to_string(),
                query: HashMap::new(),
                headers: HashMap::new(),
                body: body.as_bytes().to_vec(),
            }
        }

        fn resp_json(resp: pantheon_gateway::http::Response) -> (u16, serde_json::Value) {
            match resp {
                pantheon_gateway::http::Response::Buffered { status, body, .. } => {
                    (status, serde_json::from_slice(&body).unwrap_or_default())
                }
                _ => panic!("expected a buffered response"),
            }
        }

        fn schema_pair(path: &str, v: Value) -> BTreeMap<String, Value> {
            let mut m = BTreeMap::new();
            m.insert(path.to_string(), v);
            m
        }

        /// D-1: bool schema leaves accept "true"/"false" strings (any case);
        /// anything else is left for the strict type checker to reject, and
        /// real booleans are never touched.
        #[test]
        fn coerce_lax_bool_strings() {
            let schema = schema_pair("nightly.enabled", Value::Boolean(true));
            let mut v = Value::String("true".into());
            coerce_lax(&schema, "nightly.enabled", &mut v);
            assert_eq!(v, Value::Boolean(true));
            let mut v = Value::String(" FALSE ".into());
            coerce_lax(&schema, "nightly.enabled", &mut v);
            assert_eq!(v, Value::Boolean(false));
            let mut v = Value::String("yes".into());
            coerce_lax(&schema, "nightly.enabled", &mut v);
            assert_eq!(v, Value::String("yes".into()));
            let mut v = Value::Boolean(false);
            coerce_lax(&schema, "nightly.enabled", &mut v);
            assert_eq!(v, Value::Boolean(false));
        }

        /// Schema is the full config surface, not only keys already set:
        /// a fresh install still lists model/provider and registry keys.
        #[test]
        fn schema_lists_full_surface_on_fresh_install() {
            let (app, dir) = test_app();
            let (status, body) = resp_json(schema(&app));
            assert_eq!(status, 200);
            let fields = body["fields"].as_array().expect("fields array");
            assert!(fields.len() > 50, "only {} fields", fields.len());
            let paths: Vec<&str> = fields.iter().filter_map(|f| f["path"].as_str()).collect();
            assert!(paths.contains(&"model.provider"), "{paths:?}");
            assert!(paths.contains(&"server.port"), "{paths:?}");
            let port = fields
                .iter()
                .find(|f| f["path"] == "server.port")
                .expect("server.port field");
            assert_eq!(port["set"], false);
            assert!(port["description"].is_string());
            let _ = std::fs::remove_dir_all(&dir);
        }

        /// D-1: ISO-8601 strings coerce for datetime schema leaves;
        /// unparseable strings pass through to the type-mismatch error.
        #[test]
        fn coerce_lax_datetime_strings() {
            let schema = schema_pair(
                "scheduled.at",
                Value::Datetime("2026-01-01T00:00:00Z".parse().unwrap()),
            );
            let mut v = Value::String("2026-10-01T12:00:00Z".into());
            coerce_lax(&schema, "scheduled.at", &mut v);
            assert!(matches!(v, Value::Datetime(_)), "got {v:?}");
            let mut v = Value::String("not a date".into());
            coerce_lax(&schema, "scheduled.at", &mut v);
            assert_eq!(v, Value::String("not a date".into()));
        }

        /// D-2: the unknown-key gate accepts known keys (including sparse
        /// docs missing whole sections, and dynamic namespaces) and rejects
        /// keys the typed Config document drops on round-trip.
        #[test]
        fn probe_rejects_unknown_keys() {
            assert_eq!(
                key_known_to_config("budget.bogus_key", &Value::Integer(5)),
                Ok(false)
            );
            assert_eq!(
                key_known_to_config("nightly.enabled", &Value::Boolean(true)),
                Ok(true)
            );
            // Dynamic namespaces stay writable.
            assert_eq!(
                key_known_to_config("plugins.myplug.enabled", &Value::Boolean(true)),
                Ok(true)
            );
            // A known key under a section the sparse probe doc does not
            // otherwise mention is still accepted.
            assert_eq!(
                key_known_to_config("stt.backend", &Value::String("groq".into())),
                Ok(true)
            );
        }

        /// A key that is known but whose value has the wrong shape reports an
        /// error (which doubles as type validation for brand-new keys).
        #[test]
        fn probe_reports_wrong_shape_as_error() {
            let r = key_known_to_config("budget.max_turns", &Value::String("lots".into()));
            assert!(r.is_err(), "wrong-shaped value must Err, got {r:?}");
        }

        /// A-3: restart scoping covers the restart sections and leaves everything else
        /// live; output is sorted and deduplicated.
        #[test]
        fn restart_required_scopes() {
            let paths = [
                "stt.enabled".to_string(),
                "budget.max_turns".to_string(),
                "gateway.port".to_string(),
                "tts.provider".to_string(),
                "stt.provider".to_string(),
                "server.port".to_string(),
                "swarm.max_agents".to_string(),
            ];
            let rr = restart_required_for(paths.iter());
            assert_eq!(
                rr,
                vec![
                    "gateway".to_string(),
                    "server".to_string(),
                    "stt".to_string(),
                    "swarm".to_string(),
                    "tts".to_string()
                ]
            );
            let empty: Vec<String> = vec![];
            assert!(restart_required_for(empty.iter()).is_empty());
        }

        /// Sweep (dashboard/API): PUT /api/config must apply the change
        /// AND preserve the file's comments. Before the fix the write was
        /// a `toml::to_string_pretty` re-serialization that deleted every
        /// comment on each save (disclosed, not fixed). This also covers
        /// the corrected defaults end to end through the generic editor:
        /// web search provider TinyFish and browser backend GSD land in
        /// the file and survive a re-read.
        #[test]
        fn put_preserves_comments_and_applies_search_and_browser() {
            let (app, dir) = test_app();
            std::fs::write(
                dir.join("config.toml"),
                "# Operator note: do not delete me\n[nightly]\nenabled = false\n\n# Search provider note\n[websearch]\nprovider = \"tavily\"\n",
            )
            .expect("seed config");
            let (status, body) = resp_json(put(
                &app,
                &put_req(
                    r#"{"changes": {"websearch.provider": "tinyfish", "browser.backend": "gsd"}, "confirm": true}"#,
                ),
            ));
            assert_eq!(status, 200, "PUT must succeed: {body}");
            assert_eq!(body["comments_preserved"], serde_json::json!(true));
            let raw = std::fs::read_to_string(dir.join("config.toml")).expect("read back config");
            assert!(
                raw.contains("# Operator note: do not delete me"),
                "top comment must survive: {raw}"
            );
            assert!(
                raw.contains("# Search provider note"),
                "section comment must survive: {raw}"
            );
            let doc: Value = toml::from_str(&raw).expect("config still parses");
            assert_eq!(
                doc.get("websearch").and_then(|t| t.get("provider")),
                Some(&Value::String("tinyfish".to_string()))
            );
            assert_eq!(
                doc.get("browser").and_then(|t| t.get("backend")),
                Some(&Value::String("gsd".to_string()))
            );
            // The change is visible to the next read, not just the file.
            let (status, body) = resp_json(get(&app));
            assert_eq!(status, 200, "GET after PUT: {body}");
            assert_eq!(body["values"]["websearch"]["provider"], "tinyfish");
            assert_eq!(body["values"]["browser"]["backend"], "gsd");
            let _ = std::fs::remove_dir_all(&dir);
        }

        /// A scalar change on a commented file keeps the comment too (the
        /// nightly toggle shares the preserving writer via `apply_changes`
        /// callers and the nightly path itself).
        #[test]
        fn put_preserves_comments_on_scalar_change() {
            let (app, dir) = test_app();
            std::fs::write(
                dir.join("config.toml"),
                "# Keep me\n[nightly]\nenabled = false\n",
            )
            .expect("seed config");
            let (status, body) = resp_json(put(
                &app,
                &put_req(r#"{"changes": {"nightly.enabled": true}, "confirm": true}"#),
            ));
            assert_eq!(status, 200, "PUT must succeed: {body}");
            let raw = std::fs::read_to_string(dir.join("config.toml")).expect("read back config");
            assert!(raw.contains("# Keep me"), "comment must survive: {raw}");
            let doc: Value = toml::from_str(&raw).expect("config still parses");
            assert_eq!(
                doc.get("nightly").and_then(|t| t.get("enabled")),
                Some(&Value::Boolean(true))
            );
            let _ = std::fs::remove_dir_all(&dir);
        }

        /// A dotted-key document (`nightly.enabled = false` at top level)
        /// edits in place too: toml_edit stores dotted keys as dotted
        /// inline tables, which the `TableLike` walk already handles, so
        /// the dotted form (and the comment) survive instead of gaining a
        /// duplicate `[nightly]` section. The verification guard in
        /// `apply_edits_preserving` is the backstop for any shape the
        /// walker cannot land: it refuses the write and the caller falls
        /// back to a valid re-serialization rather than a corrupt file.
        #[test]
        fn put_on_dotted_key_doc_preserves_dotted_form() {
            let (app, dir) = test_app();
            std::fs::write(
                dir.join("config.toml"),
                "# Keep me\nnightly.enabled = false\n",
            )
            .expect("seed config");
            let (status, body) = resp_json(put(
                &app,
                &put_req(r#"{"changes": {"nightly.enabled": true}, "confirm": true}"#),
            ));
            assert_eq!(status, 200, "PUT must succeed: {body}");
            assert_eq!(body["comments_preserved"], serde_json::json!(true));
            let raw = std::fs::read_to_string(dir.join("config.toml")).expect("read back config");
            assert!(raw.contains("# Keep me"), "comment must survive: {raw}");
            assert!(
                raw.contains("nightly.enabled = true"),
                "dotted form must survive, not gain a [nightly] section: {raw}"
            );
            assert!(
                !raw.contains("[nightly]"),
                "no duplicate section may appear: {raw}"
            );
            let doc: Value = toml::from_str(&raw).expect("output must still parse");
            assert_eq!(
                doc.get("nightly").and_then(|t| t.get("enabled")),
                Some(&Value::Boolean(true))
            );
            let _ = std::fs::remove_dir_all(&dir);
        }

        /// Removal through the preserving writer keeps unrelated comments
        /// and sections intact. (A comment attached to the removed
        /// section's own header goes with that section - it documented
        /// the removed thing - so the surviving comment lives on the
        /// surviving section here.)
        #[test]
        fn remove_preserves_comments_elsewhere() {
            let (app, dir) = test_app();
            std::fs::write(
                dir.join("config.toml"),
                "[websearch]\nprovider = \"tinyfish\"\n\n# Keep me\n[nightly]\nenabled = true\n",
            )
            .expect("seed config");
            let removed = match remove_paths(&app, &["websearch.provider"]) {
                Ok(v) => v,
                Err(_) => panic!("remove succeeds"),
            };
            assert_eq!(removed, vec!["websearch.provider".to_string()]);
            let raw = std::fs::read_to_string(dir.join("config.toml")).expect("read back config");
            assert!(raw.contains("# Keep me"), "comment must survive: {raw}");
            assert!(
                !raw.contains("tinyfish"),
                "removed value must be gone: {raw}"
            );
            let doc: Value = toml::from_str(&raw).expect("config still parses");
            assert_eq!(
                doc.get("nightly").and_then(|t| t.get("enabled")),
                Some(&Value::Boolean(true))
            );
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn redact_values_hides_secret_leaves() {
            let mut v = serde_json::json!({
                "model": {"provider": "openai"},
                "gateway": {"channels": {"bot": {"token_secret": "shh"}}},
                "mcp": {"servers": {"srv": {"env": {"KEY": "literal-secret"}}}},
            });
            redact_values("", &mut v);
            assert_eq!(v["model"]["provider"], "openai");
            assert_eq!(
                v["gateway"]["channels"]["bot"]["token_secret"],
                "[redacted]"
            );
            assert_eq!(v["mcp"]["servers"]["srv"]["env"]["KEY"], "[redacted]");
        }

        /// The writer PUT uses (`apply_edits_preserving`, via `set_path_like`) keeps a
        /// trailing comment on the changed key, not just the comments above it:
        /// replacing the value wholesale drops the value's decor, which is where the
        /// trailing comment lives.
        #[test]
        fn apply_edits_preserving_keeps_trailing_comment() {
            let raw = "[nightly]\nenabled = false # trailing comment\n";
            let mut changes = BTreeMap::new();
            changes.insert("nightly.enabled".to_string(), Value::Boolean(true));
            let out = apply_edits_preserving(raw, &changes).unwrap();
            assert!(out.contains("enabled = true # trailing comment"), "{out}");
        }

        /// End to end: a confirmed PUT through [`apply_changes`] rewrites
        /// only the changed value; comments and formatting survive.
        #[test]
        fn put_preserves_comments_end_to_end() {
            let dir =
                std::env::temp_dir().join(format!("pantheon-dec-web-put-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let raw = "# Top comment: operator notes live here\n[nightly]\n# Friday rule: do not flip without asking\nenabled = false # trailing comment\n\n[budget]\nmax_turns = 10 # keep this limit\n";
            std::fs::write(dir.join("config.toml"), raw).unwrap();
            let app = crate::App {
                data_dir: dir.clone(),
                token: "test-token".to_string(),
                bind: "127.0.0.1".to_string(),
                bind_all: false,
                on_approval: None,
                send_locks: Default::default(),
                ui_action_locks: Default::default(),
                turn_children: Default::default(),
                swarm: crate::swarm::orchestrator_for(&dir),
                desktop: Default::default(),
            };
            let mut changes = BTreeMap::new();
            changes.insert("nightly.enabled".to_string(), Value::Boolean(true));
            let resp = apply_changes(&app, &changes, true);
            let (status, body) = match &resp {
                pantheon_gateway::http::Response::Buffered { status, body, .. } => {
                    (*status, String::from_utf8_lossy(body).to_string())
                }
                _ => panic!("expected a buffered response"),
            };
            assert_eq!(status, 200, "{body}");
            let out = std::fs::read_to_string(dir.join("config.toml")).unwrap();
            assert!(out.contains("# Top comment"), "{out}");
            assert!(out.contains("# Friday rule"), "{out}");
            assert!(out.contains("# trailing comment"), "{out}");
            assert!(out.contains("# keep this limit"), "{out}");
            assert!(out.contains("enabled = true"), "{out}");
            assert!(out.contains("max_turns = 10"), "{out}");
            let _ = std::fs::remove_dir_all(&dir);
        }

        /// Fresh install: no config.toml on disk. Reading is an empty
        /// document and the first save creates the file, so provider
        /// setup from the mobile app works without `pantheon setup`.
        #[test]
        fn first_save_creates_missing_config() {
            let (app, dir) = test_app();
            let (doc, raw) = match read_doc(&dir) {
                Ok(d) => d,
                Err(_) => panic!("missing config reads empty"),
            };
            assert_eq!(doc, Value::Table(Default::default()));
            assert!(raw.is_empty());
            let mut changes = BTreeMap::new();
            changes.insert(
                "model.provider".to_string(),
                Value::String("anthropic".to_string()),
            );
            changes.insert(
                "model.model".to_string(),
                Value::String("claude-sonnet-4-6".to_string()),
            );
            let resp = apply_changes(&app, &changes, true);
            let (status, body) = match &resp {
                pantheon_gateway::http::Response::Buffered { status, body, .. } => {
                    (*status, String::from_utf8_lossy(body).to_string())
                }
                _ => panic!("expected a buffered response"),
            };
            assert_eq!(status, 200, "{body}");
            let out = std::fs::read_to_string(dir.join("config.toml")).unwrap();
            assert!(out.contains("[model]"), "{out}");
            assert!(out.contains("anthropic"), "{out}");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}

pub mod env {
    //! `.env` key manager for `<data_dir>/.env`.
    //!
    //! Every read and write goes through the secrets crate: a
    //! [`pantheon_secrets::DotenvVault`] over the file behind a
    //! [`pantheon_secrets::SecretsBroker`], so dotenv keys get the same name
    //! validation and contracts as every other secret backend.
    //!
    //! Values are write-only from the UI: `GET` returns names with a fully
    //! masked placeholder (`••••`) - never secret material, not even partial.
    //! `PUT` takes a two-phase confirm (name-only preview first). Values are
    //! never logged - the server logs nothing per request at all.

    use crate::{bad_json, body_json, err_json, json_ok, App};
    use pantheon_api::dotenv::valid_key;
    use pantheon_gateway::http::{Request, Response};
    use pantheon_secrets::{DotenvVault, EnvVault, SecretsBroker};

    /// Broker over exactly the `.env` file: no process-env fallback, so
    /// `names`/`resolve` reflect the file and nothing else.
    fn broker_for(app: &App) -> SecretsBroker {
        SecretsBroker::new()
            .with_vault(Box::new(DotenvVault::new(&app.data_dir)))
            .with_env(EnvVault::from_map(Vec::<(&str, &str)>::new()))
    }

    /// `GET /api/env`: key names with fully masked values, "used by"
    /// cross-reference against the config's `api_key` blocks, and whether the
    /// process environment currently shadows the file (exported vars beat the
    /// file). Secret material never leaves the server.
    pub fn list(app: &App) -> Response {
        let broker = broker_for(app);
        let used_by = super::config::secret_ref_names(&app.data_dir);
        // The name list may be partial (a vault that cannot enumerate, e.g.
        // the OS keychain, is reported here rather than silently omitted).
        let (names, warnings) = broker.names_with_warnings();
        let keys: Vec<serde_json::Value> = names
            .iter()
            .map(|k| {
                let used: Vec<&String> = used_by
                    .iter()
                    .filter(|(_, name)| name == k)
                    .map(|(path, _)| path)
                    .collect();
                serde_json::json!({
                    "key": k,
                    "redacted": "••••",
                    "used_by": used,
                    "shadowed_by_process_env": std::env::var_os(k).is_some(),
                })
            })
            .collect();
        json_ok(serde_json::json!({"keys": keys, "warnings": warnings}))
    }

    /// `PUT /api/env`: `{upserts: {KEY: value}, deletes: [KEY], confirm?}`.
    /// Without `confirm` returns the name-only preview; with it, applies
    /// via one atomic batch write (validation failures abort before any
    /// write).
    pub fn put(app: &App, req: &Request) -> Response {
        let body = match body_json(req) {
            Ok(v) => v,
            Err(r) => return r,
        };
        let confirm = body
            .get("confirm")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let mut upserts: Vec<(String, String)> = Vec::new();
        if let Some(obj) = body.get("upserts").and_then(|v| v.as_object()) {
            for (k, v) in obj {
                let val = match v.as_str() {
                    Some(s) => s,
                    None => return bad_json(&format!("value for '{k}' must be a string")),
                };
                if !valid_key(k) {
                    return bad_json(&format!("invalid key name '{k}'"));
                }
                if val.contains('\n') || val.contains('\r') {
                    return bad_json(&format!("value for '{k}' must be single-line"));
                }
                upserts.push((k.clone(), val.to_string()));
            }
        }
        let mut deletes: Vec<String> = Vec::new();
        if let Some(arr) = body.get("deletes").and_then(|v| v.as_array()) {
            for v in arr {
                let k = match v.as_str() {
                    Some(s) => s,
                    None => return bad_json("deletes must be an array of key names"),
                };
                if !valid_key(k) {
                    return bad_json(&format!("invalid key name '{k}'"));
                }
                deletes.push(k.to_string());
            }
        }
        if upserts.is_empty() && deletes.is_empty() {
            return bad_json("nothing to do: supply upserts and/or deletes");
        }
        let broker = broker_for(app);
        // Name-only preview: which keys are added, changed, deleted.
        let mut added = Vec::new();
        let mut changed = Vec::new();
        for (k, _) in &upserts {
            if deletes.iter().any(|d| d == k) {
                return bad_json(&format!("'{k}' is both upserted and deleted"));
            }
            match broker.resolve(k).ok().flatten().is_some() {
                true => changed.push(k.clone()),
                false => added.push(k.clone()),
            }
        }
        if !confirm {
            return json_ok(serde_json::json!({
                "preview": true,
                "added": added,
                "changed": changed,
                "deleted": deletes,
                "note": "key names only. Values are write-only. Resubmit with confirm=true to apply",
            }));
        }
        // One atomic commit for the whole PUT: the batch writer applies
        // every upsert and delete in a single read-modify-write
        // (temp-file + rename under the process-wide dotenv lock), so a
        // crash or a concurrent request never leaves a half-applied PUT.
        // This writes the same `<data_dir>/.env` the broker's DotenvVault
        // wraps; names and single-line values were validated above, and
        // the batch writer re-validates defensively.
        if let Err(e) = pantheon_api::dotenv::apply_dotenv_batch(
            &app.data_dir,
            &upserts
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect::<Vec<_>>(),
            &deletes,
        ) {
            return err_json(500, "ENV", &format!("write .env: {e}"));
        }
        json_ok(serde_json::json!({
            "ok": true,
            "added": added,
            "changed": changed,
            "deleted": deletes,
        }))
    }

    /// `DELETE /api/env/:key`
    pub fn delete(app: &App, key: &str) -> Response {
        if !valid_key(key) {
            return bad_json(&format!("invalid key name '{key}'"));
        }
        let broker = broker_for(app);
        let existed = broker.resolve(key).ok().flatten().is_some();
        if let Err(e) = broker.delete(key) {
            return err_json(500, "ENV", &format!("delete: {e}"));
        }
        if existed {
            json_ok(serde_json::json!({"ok": true}))
        } else {
            err_json(404, "NOT_FOUND", "no such key")
        }
    }

    /// Item 5: redaction tests - the `.env` key manager never lets secret
    /// material leave the server. `GET /api/env` returns names with a fully
    /// masked placeholder; `PUT` previews (and confirms) with key names
    /// only.
    #[cfg(test)]
    mod env_redaction_tests {
        use super::*;
        use crate::swarm;
        use std::collections::HashMap;
        use std::path::PathBuf;
        use std::sync::atomic::{AtomicU64, Ordering};

        static SEQ: AtomicU64 = AtomicU64::new(0);

        fn test_app() -> (App, PathBuf) {
            let dir = std::env::temp_dir().join(format!(
                "pantheon-dashboard-env-redact-{}-{}",
                std::process::id(),
                SEQ.fetch_add(1, Ordering::SeqCst)
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("create temp data dir");
            let app = App {
                data_dir: dir.clone(),
                token: "test-token".to_string(),
                bind: "127.0.0.1".to_string(),
                bind_all: false,
                on_approval: None,
                send_locks: Default::default(),
                ui_action_locks: Default::default(),
                turn_children: Default::default(),
                swarm: swarm::orchestrator_for(&dir),
                desktop: Default::default(),
            };
            (app, dir)
        }

        fn body_of(resp: &Response) -> String {
            match resp {
                Response::Buffered { body, .. } => {
                    String::from_utf8(body.clone()).expect("json body")
                }
                _ => panic!("expected a buffered response"),
            }
        }

        fn put_req(body: &[u8]) -> Request {
            Request {
                method: "PUT".to_string(),
                path: "/api/env".to_string(),
                query: HashMap::new(),
                headers: HashMap::new(),
                body: body.to_vec(),
            }
        }

        #[test]
        fn list_masks_values_with_placeholder() {
            let (app, _dir) = test_app();
            pantheon_api::dotenv::upsert_dotenv_file(
                &app.data_dir,
                ".env",
                "TEST_LIST_SECRET",
                "s3cr3t-value",
            )
            .expect("seed .env");
            let body = body_of(&list(&app));
            assert!(
                body.contains("TEST_LIST_SECRET"),
                "the key name is listed: {body}"
            );
            assert!(body.contains("••••"), "values are masked: {body}");
            assert!(
                !body.contains("s3cr3t-value"),
                "secret material must not appear in list JSON: {body}"
            );
        }

        #[test]
        fn put_preview_is_name_only_and_writes_nothing() {
            let (app, _dir) = test_app();
            let body = body_of(&put(
                &app,
                &put_req(br#"{"upserts":{"TEST_PREVIEW_KEY":"s3cr3t-value"}}"#),
            ));
            assert!(
                body.contains("\"preview\":true"),
                "unconfirmed PUT previews: {body}"
            );
            assert!(
                body.contains("TEST_PREVIEW_KEY"),
                "preview names the key: {body}"
            );
            assert!(
                !body.contains("s3cr3t-value"),
                "preview must not echo the value: {body}"
            );
            let env_path = app.data_dir.join(".env");
            let written = std::fs::read_to_string(&env_path).unwrap_or_default();
            assert!(
                !written.contains("TEST_PREVIEW_KEY"),
                "preview must not write the file"
            );
        }

        #[test]
        fn put_confirm_applies_but_response_stays_name_only() {
            let (app, _dir) = test_app();
            let body = body_of(&put(
                &app,
                &put_req(br#"{"upserts":{"TEST_CONFIRM_KEY":"s3cr3t-value"},"confirm":true}"#),
            ));
            assert!(
                body.contains("\"ok\":true"),
                "confirmed PUT applies: {body}"
            );
            assert!(
                body.contains("TEST_CONFIRM_KEY") && !body.contains("s3cr3t-value"),
                "confirm response carries names only: {body}"
            );
            // The value reached the file (write-only path works)...
            let written = std::fs::read_to_string(app.data_dir.join(".env")).unwrap_or_default();
            assert!(written.contains("TEST_CONFIRM_KEY"));
            // ...but the list endpoint still masks it.
            let listed = body_of(&list(&app));
            assert!(
                !listed.contains("s3cr3t-value"),
                "list masks after write: {listed}"
            );
        }
    }
}

pub mod models {
    //! Model catalog picker: `GET /api/models`.
    //!
    //! Lists every selectable provider with its models, whether a key is
    //! present in the dotenv, and key counts, so the UI can offer a real
    //! picker instead of a free-text field. The default provider/model is
    //! already editable through `PUT /api/config` (`model.provider`,
    //! `model.model`); this endpoint feeds the choices.
    //!
    //! Model lists are discovered live from each keyed provider's
    //! OpenAI-compatible `GET {base}/models` endpoint (in parallel, with a
    //! short timeout), falling back to the curated catalog rows when a
    //! provider is unreachable or speaks a different protocol. The catalog
    //! is a seed, not a ceiling: a stale embedded list must not hide the
    //! models a provider actually serves.

    use crate::{json_ok, App};
    use std::time::Duration;

    /// `GET /api/models`: `{providers: [{id, label, key_env, has_key,
    /// key_count, models: [...], source}]}`. `source` is `live` when the
    /// list came from the provider, `catalog` when it fell back.
    pub fn list(app: &App) -> pantheon_gateway::http::Response {
        struct Row {
            meta: pantheon_providers::catalog::ProviderMeta,
            key_env: String,
            key_count: usize,
            first_key: String,
            static_models: Vec<serde_json::Value>,
        }
        let mut rows: Vec<Row> = Vec::new();
        for meta in pantheon_providers::catalog::selectable_providers() {
            let key_env = if meta.key_env.trim().is_empty() {
                format!(
                    "PANTHEON_KEY_{}",
                    pantheon_providers::catalog::env_part(&meta.id)
                )
            } else {
                meta.key_env.clone()
            };
            // Both the vendor-native name (catalog key_env) and the
            // Pantheon pool name (PANTHEON_KEY_<ID>) count.
            let pool_env = format!(
                "PANTHEON_KEY_{}",
                pantheon_providers::catalog::env_part(&meta.id)
            );
            let raw = pantheon_api::dotenv::read_dotenv_value(&app.data_dir, &key_env)
                .unwrap_or_default();
            let pool_raw = pantheon_api::dotenv::read_dotenv_value(&app.data_dir, &pool_env)
                .unwrap_or_default();
            let keys: Vec<String> = raw
                .split(',')
                .chain(pool_raw.split(','))
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            let static_models: Vec<serde_json::Value> = pantheon_providers::catalog::catalog()
                .providers
                .iter()
                .find(|p| p.id == meta.id)
                .map(|p| {
                    p.models
                        .iter()
                        .map(|m| {
                            serde_json::json!({"id": m.model, "reasoning": m.reasoning, "vision": m.vision, "video": m.video, "context_limit": m.context_limit})
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            rows.push(Row {
                first_key: keys.first().cloned().unwrap_or_default(),
                key_count: keys.len(),
                meta,
                key_env,
                static_models,
            });
        }

        // Live discovery runs in parallel so one slow endpoint cannot add
        // its timeout to every other provider's. SigV4 providers and
        // templated base URLs have no plain Bearer /models surface, so they
        // keep their catalog rows.
        let mut live: Vec<Option<Vec<serde_json::Value>>> = vec![None; rows.len()];
        std::thread::scope(|scope| {
            let mut handles = Vec::new();
            for (i, row) in rows.iter().enumerate() {
                if row.key_count == 0 || row.meta.sigv4 {
                    continue;
                }
                let base = pantheon_providers::catalog::base_url_for(&row.meta.id);
                if base.contains('{')
                    || !(base.starts_with("http://") || base.starts_with("https://"))
                {
                    continue;
                }
                let header = row.meta.key_header.clone();
                let key = row.first_key.clone();
                handles.push((i, scope.spawn(move || live_models(&base, &header, &key))));
            }
            for (i, handle) in handles {
                live[i] = handle.join().unwrap_or(None);
            }
        });

        let mut out: Vec<serde_json::Value> = Vec::new();
        for (i, row) in rows.into_iter().enumerate() {
            let (models, source) = match live[i].take() {
                Some(m) if !m.is_empty() => (m, "live"),
                _ => (row.static_models, "catalog"),
            };
            out.push(serde_json::json!({
                "id": row.meta.id,
                "label": row.meta.label,
                "base_url": row.meta.base_url,
                "api_mode": match row.meta.api_mode {
                    pantheon_providers::catalog::ApiMode::OpenAi => "openai",
                    pantheon_providers::catalog::ApiMode::Anthropic => "anthropic",
                    pantheon_providers::catalog::ApiMode::Gemini => "gemini",
                },
                "recommended": row.meta.recommended,
                "prominent": row.meta.prominent,
                "tag": row.meta.tag,
                "key_env": row.key_env,
                "has_key": row.key_count > 0,
                "key_count": row.key_count,
                "models": models,
                "source": source,
            }));
        }
        json_ok(serde_json::json!({"providers": out}))
    }

    /// Fetch a provider's live model list from its OpenAI-compatible
    /// `/models` endpoint. `None` on any failure (unreachable, non-2xx,
    /// unexpected shape) so the caller falls back to the catalog. Accepts
    /// the common shapes: `{data:[{id}]}`, `{models:[{id}]}`, a top-level
    /// array of objects or strings.
    fn live_models(base_url: &str, key_header: &str, key: &str) -> Option<Vec<serde_json::Value>> {
        let url = format!("{}/models", base_url.trim_end_matches('/'));
        let (hname, hvalue) = pantheon_providers::http::auth_header_pair(key_header, key);
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(6)))
            .http_status_as_error(false)
            .tls_config(
                ureq::tls::TlsConfig::builder()
                    .root_certs(ureq::tls::RootCerts::PlatformVerifier)
                    .build(),
            )
            .build()
            .new_agent();
        let mut resp = agent
            .get(&url)
            .header("User-Agent", "pantheon-model-picker")
            .header("Accept", "application/json")
            .header(&hname, &hvalue)
            .call()
            .ok()?;
        if resp.status().as_u16() >= 400 {
            return None;
        }
        let body = resp.body_mut().read_to_string().ok()?;
        parse_model_ids(&body)
    }

    /// Pull model ids out of a `/models` response body. Pure, so the shape
    /// handling is unit-testable without a network.
    fn parse_model_ids(body: &str) -> Option<Vec<serde_json::Value>> {
        let v: serde_json::Value = serde_json::from_str(body).ok()?;
        let items = v
            .get("data")
            .and_then(|d| d.as_array())
            .or_else(|| v.get("models").and_then(|d| d.as_array()))
            .or_else(|| v.as_array())?;
        let mut out: Vec<serde_json::Value> = Vec::new();
        for item in items {
            let Some(id) = item
                .get("id")
                .and_then(|i| i.as_str())
                .or_else(|| item.as_str())
            else {
                continue;
            };
            if id.trim().is_empty() {
                continue;
            }
            let context = item
                .get("context_length")
                .and_then(|c| c.as_u64())
                .or_else(|| item.get("context_window").and_then(|c| c.as_u64()));
            out.push(serde_json::json!({
                "id": id,
                "reasoning": false,
                "vision": false,
                "video": false,
                "context_limit": context,
            }));
        }
        if out.is_empty() {
            None
        } else {
            Some(out)
        }
    }

    #[cfg(test)]
    mod tests {
        use super::parse_model_ids;

        #[test]
        fn parses_openai_data_shape() {
            let m = parse_model_ids(r#"{"data":[{"id":"gpt-4o"},{"id":"gpt-4o-mini"}]}"#).unwrap();
            assert_eq!(m.len(), 2);
            assert_eq!(m[0]["id"], "gpt-4o");
        }

        #[test]
        fn parses_openrouter_context_length() {
            let m = parse_model_ids(r#"{"data":[{"id":"x/y","context_length":128000}]}"#).unwrap();
            assert_eq!(m[0]["context_limit"], 128000);
        }

        #[test]
        fn parses_models_array_and_string_array() {
            assert!(parse_model_ids(r#"{"models":[{"id":"a"}]}"#).is_some());
            assert!(parse_model_ids(r#"["a","b"]"#).is_some());
        }

        #[test]
        fn skips_items_without_an_id() {
            let m = parse_model_ids(r#"{"data":[{"id":"a"},{"noid":true}]}"#).unwrap();
            assert_eq!(m.len(), 1);
        }

        #[test]
        fn rejects_empty_and_garbage() {
            assert!(parse_model_ids("not json").is_none());
            assert!(parse_model_ids(r#"{"data":[]}"#).is_none());
            assert!(parse_model_ids(r#"{"object":"list"}"#).is_none());
        }
    }
}

pub mod auth {
    //! Structured provider key pools: `GET /api/auth`, `POST /api/auth/add`,
    //! `POST /api/auth/remove`, `POST /api/auth/priority`, `POST /api/auth/policy`.
    //!
    //! Mirrors `pantheon auth` for the browser. Keys live once per provider
    //! as `PANTHEON_KEY_<PROVIDER>` (comma stacked). Aux slots and fallbacks
    //! pick providers/models from the catalog and share these keys; they
    //! never own keys, so this is the single key-management surface.
    //! Reads never return key material: only masked previews.

    use crate::{bad_json, body_json, err_json, json_ok, App};
    use pantheon_gateway::http::{Request, Response};

    fn key_name(provider: &str) -> String {
        format!(
            "PANTHEON_KEY_{}",
            pantheon_providers::catalog::env_part(provider)
        )
    }

    /// Provider ids become the env key suffix `PANTHEON_KEY_<PROVIDER>`, so
    /// they must be a plain token.
    fn valid_provider(provider: &str) -> bool {
        !provider.is_empty()
            && provider
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    }

    fn mask(key: &str) -> String {
        let chars: Vec<char> = key.chars().collect();
        if chars.len() <= 8 {
            "****".to_string()
        } else {
            let head: String = chars.iter().take(4).collect();
            let tail: String = chars.iter().skip(chars.len() - 4).collect();
            format!("{head}...{tail}")
        }
    }

    fn read_keys(app: &App, provider: &str) -> Vec<String> {
        let name = key_name(provider);
        let raw = pantheon_api::dotenv::read_dotenv_value(&app.data_dir, &name).unwrap_or_default();
        raw.split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect()
    }

    fn write_keys(app: &App, provider: &str, keys: &[String]) -> Result<(), Response> {
        let name = key_name(provider);
        if keys.is_empty() {
            let _ = pantheon_api::dotenv::delete_dotenv_key(&app.data_dir, &name);
        } else {
            pantheon_api::dotenv::upsert_dotenv(&app.data_dir, &name, &keys.join(","))
                .map_err(|e| err_json(500, "AUTH", &format!("write {name}: {e}")))?;
        }
        Ok(())
    }

    fn providers(app: &App) -> Vec<String> {
        let path = pantheon_api::dotenv::dotenv_file_path(&app.data_dir, ".env");
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        let parsed = pantheon_api::dotenv::parse_dotenv(&text);
        let mut out: Vec<String> = parsed
            .iter()
            .filter_map(|(k, _)| {
                k.strip_prefix("PANTHEON_KEY_")
                    .map(|p| p.to_ascii_lowercase())
            })
            .collect();
        out.sort();
        out.dedup();
        out
    }

    /// `GET /api/auth`: pools with masked previews + current rotation.
    pub fn list(app: &App) -> Response {
        let policy =
            pantheon_api::dotenv::read_dotenv_value(&app.data_dir, "PANTHEON_AUTH_ROTATION")
                .filter(|v| !v.trim().is_empty())
                .unwrap_or_else(|| "fill_first".to_string());
        let mut pools: Vec<serde_json::Value> = Vec::new();
        for provider in providers(app) {
            let keys = read_keys(app, &provider);
            if keys.is_empty() {
                continue;
            }
            pools.push(serde_json::json!({
                "provider": provider,
                "key_env": key_name(&provider),
                "count": keys.len(),
                "keys": keys.iter().enumerate().map(|(i, k)| serde_json::json!({
                    "index": i,
                    "preview": mask(k),
                    "priority": i,
                })).collect::<Vec<_>>(),
            }));
        }
        json_ok(serde_json::json!({"pools": pools, "rotation": policy}))
    }

    /// `POST /api/auth/add`: `{provider, key}` stacks a key.
    pub fn add(app: &App, req: &Request) -> Response {
        let body = match body_json(req) {
            Ok(v) => v,
            Err(r) => return r,
        };
        let provider = body
            .get("provider")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        let key = body
            .get("key")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        if !valid_provider(provider) {
            return bad_json("provider must be letters, digits, '_' or '-'");
        }
        if key.is_empty() || key.contains(',') {
            return bad_json("a non-empty key without commas is required");
        }
        let mut keys = read_keys(app, provider);
        if keys.iter().any(|k| k == key) {
            return json_ok(serde_json::json!({"added": false, "count": keys.len()}));
        }
        keys.push(key.to_string());
        if let Err(r) = write_keys(app, provider, &keys) {
            return r;
        }
        json_ok(serde_json::json!({"added": true, "count": keys.len()}))
    }

    /// `POST /api/auth/remove`: `{provider, index?}` removes one key
    /// (default: last).
    pub fn remove(app: &App, req: &Request) -> Response {
        let body = match body_json(req) {
            Ok(v) => v,
            Err(r) => return r,
        };
        let provider = body
            .get("provider")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        if !valid_provider(provider) {
            return bad_json("provider must be letters, digits, '_' or '-'");
        }
        let mut keys = read_keys(app, provider);
        if keys.is_empty() {
            return err_json(404, "AUTH", "provider has no keys");
        }
        let idx = body
            .get("index")
            .and_then(|v| v.as_u64())
            .map(|v| v as usize)
            .unwrap_or_else(|| keys.len() - 1);
        if idx >= keys.len() {
            return bad_json(&format!("index out of range (0..{})", keys.len()));
        }
        let removed = keys.remove(idx);
        if let Err(r) = write_keys(app, provider, &keys) {
            return r;
        }
        json_ok(serde_json::json!({
            "removed": mask(&removed),
            "count": keys.len(),
        }))
    }

    /// `POST /api/auth/priority`: `{provider, from, to}` reorders.
    pub fn priority(app: &App, req: &Request) -> Response {
        let body = match body_json(req) {
            Ok(v) => v,
            Err(r) => return r,
        };
        let provider = body
            .get("provider")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        let from = body
            .get("from")
            .and_then(|v| v.as_u64())
            .map(|v| v as usize);
        let to = body.get("to").and_then(|v| v.as_u64()).map(|v| v as usize);
        let (from, to) = match (from, to) {
            (Some(f), Some(t)) => (f, t),
            _ => return bad_json("from and to indexes are required"),
        };
        if !valid_provider(provider) {
            return bad_json("provider must be letters, digits, '_' or '-'");
        }
        let mut keys = read_keys(app, provider);
        if from >= keys.len() || to >= keys.len() {
            return bad_json(&format!("index out of range (0..{})", keys.len()));
        }
        let k = keys.remove(from);
        keys.insert(to, k);
        if let Err(r) = write_keys(app, provider, &keys) {
            return r;
        }
        json_ok(serde_json::json!({"moved": [from, to], "count": keys.len()}))
    }

    /// `POST /api/auth/policy`: `{policy: fill_first|round_robin|random}`.
    pub fn policy(app: &App, req: &Request) -> Response {
        let body = match body_json(req) {
            Ok(v) => v,
            Err(r) => return r,
        };
        let policy = body
            .get("policy")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        match policy.as_str() {
            "fill_first" | "round_robin" | "random" => {}
            _ => {
                return bad_json("policy must be fill_first, round_robin, or random");
            }
        }
        pantheon_api::dotenv::upsert_dotenv(&app.data_dir, "PANTHEON_AUTH_ROTATION", &policy)
            .map_err(|e| err_json(500, "AUTH", &format!("write policy: {e}")))
            .map(|_| json_ok(serde_json::json!({"rotation": policy})))
            .unwrap_or_else(|r| r)
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::swarm;
        use std::collections::HashMap;
        use std::path::PathBuf;
        use std::sync::atomic::{AtomicU64, Ordering};

        static SEQ: AtomicU64 = AtomicU64::new(0);

        fn test_app() -> (App, PathBuf) {
            let dir = std::env::temp_dir().join(format!(
                "pantheon-dashboard-auth-test-{}-{}",
                std::process::id(),
                SEQ.fetch_add(1, Ordering::SeqCst)
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("create temp data dir");
            let app = App {
                data_dir: dir.clone(),
                token: "test-token".to_string(),
                bind: "127.0.0.1".to_string(),
                bind_all: false,
                on_approval: None,
                send_locks: Default::default(),
                ui_action_locks: Default::default(),
                turn_children: Default::default(),
                swarm: swarm::orchestrator_for(&dir),
                desktop: Default::default(),
            };
            (app, dir)
        }

        fn body_of(resp: &Response) -> String {
            match resp {
                Response::Buffered { body, .. } => {
                    String::from_utf8(body.clone()).expect("json body")
                }
                _ => panic!("expected a buffered response"),
            }
        }

        fn post(body: &[u8]) -> Request {
            Request {
                method: "POST".to_string(),
                path: "/api/auth/add".to_string(),
                query: HashMap::new(),
                headers: HashMap::new(),
                body: body.to_vec(),
            }
        }

        #[test]
        fn hyphenated_provider_uses_a_valid_env_key() {
            let (app, _dir) = test_app();
            let resp = add(
                &app,
                &post(br#"{"provider":"nvidia-nim","key":"nvapi-test-secret"}"#),
            );
            let body = body_of(&resp);
            assert!(body.contains("\"added\":true"), "{body}");
            let env = std::fs::read_to_string(app.data_dir.join(".env")).unwrap_or_default();
            assert!(env.contains("PANTHEON_KEY_NVIDIA_NIM="), "{env}");
            assert!(env.contains("nvapi-test-secret"), "{env}");
            let listed = body_of(&list(&app));
            assert!(listed.contains("\"provider\":\"nvidia_nim\""), "{listed}");
        }

        #[test]
        fn provider_charset_is_still_validated() {
            let (app, _dir) = test_app();
            let resp = add(&app, &post(br#"{"provider":"bad name!","key":"k"}"#));
            let status = match resp {
                Response::Buffered { status, .. } => status,
                _ => 0,
            };
            assert_eq!(status, 400);
        }
    }
}

pub mod oauth {
    //! OAuth connection status: `GET /api/oauth/status`.
    //!
    //! Read-only presence metadata for the mobile app's OAuth screen. The
    //! response contract is fixed - the mobile app is built against it, do
    //! not change field names or shapes:
    //!
    //! ```json
    //! {"providers": [
    //!   {"id": "github", "connected": true,
    //!    "scopes": ["read:user"], "expires_at": "2026-10-14T20:00:00.000Z"},
    //!   {"id": "google", "connected": false, "scopes": [], "expires_at": null}
    //! ]}
    //! ```
    //!
    //! `expires_at` is RFC-3339 UTC with millis (same shape as the rest of the
    //! dashboard API) or null.
    //!
    //! Never token material: [`pantheon_secrets::oauth::OAuthStore::status`]
    //! returns presence, scopes, and expiry only. A store read failure for
    //! one provider degrades that row to disconnected - status must never
    //! fail the whole response.

    use crate::{err_json, json_ok, App};
    use pantheon_gateway::http::{Request, Response};
    use std::time::{SystemTime, UNIX_EPOCH};

    /// One provider's status row. Field names are the mobile contract.
    fn provider_row(id: &str, broker: &pantheon_secrets::SecretsBroker) -> serde_json::Value {
        let store = pantheon_secrets::oauth::OAuthStore::new(broker);
        let (connected, scopes, expires_at) = match store.status(id) {
            Ok(s) => (
                s.connected,
                s.scopes,
                s.expires_at.and_then(system_time_rfc3339),
            ),
            Err(_) => (false, Vec::new(), None),
        };
        serde_json::json!({
            "id": id,
            "connected": connected,
            "scopes": scopes,
            "expires_at": expires_at,
        })
    }

    /// SystemTime as RFC-3339 UTC (`2026-10-14T20:00:00Z`), or `None` when
    /// unrepresentable. Millis precision is dropped: whole seconds, matching
    /// the token meta's stored granularity.
    fn system_time_rfc3339(t: SystemTime) -> Option<String> {
        let ms = t
            .duration_since(UNIX_EPOCH)
            .ok()?
            .as_millis()
            .try_into()
            .ok()?;
        Some(crate::browser::ts_rfc3339(ms))
    }

    /// `GET /api/oauth/status` → `{providers: [...]}` in
    /// [`pantheon_secrets::oauth::PROVIDERS`] order.
    pub fn status(app: &App, _req: &Request) -> Response {
        let cfg = match crate::session_factory::load_config(&app.data_dir) {
            Ok(cfg) => cfg,
            Err(e) => return err_json(500, "OAUTH", &format!("load config: {e}")),
        };
        let broker = crate::session_factory::secrets_broker(cfg.as_ref());
        let providers: Vec<serde_json::Value> = pantheon_secrets::oauth::PROVIDERS
            .iter()
            .map(|p| provider_row(p.id, &broker))
            .collect();
        json_ok(serde_json::json!({ "providers": providers }))
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use pantheon_secrets::oauth::OAuthToken;
        use pantheon_secrets::{MemoryVault, SecretValue, SecretsBroker};

        fn memory_broker() -> SecretsBroker {
            SecretsBroker::new().with_vault(Box::new(MemoryVault::new()))
        }

        fn status_json(broker: &SecretsBroker) -> serde_json::Value {
            let providers: Vec<serde_json::Value> = pantheon_secrets::oauth::PROVIDERS
                .iter()
                .map(|p| provider_row(p.id, broker))
                .collect();
            serde_json::json!({ "providers": providers })
        }

        #[test]
        fn all_disconnected_shape() {
            let v = status_json(&memory_broker());
            let providers = v["providers"].as_array().unwrap();
            assert_eq!(providers.len(), 4);
            let ids: Vec<&str> = providers
                .iter()
                .map(|p| p["id"].as_str().unwrap())
                .collect();
            assert_eq!(ids, vec!["github", "google", "notion", "spotify"]);
            for p in providers {
                assert_eq!(p["connected"], false);
                assert_eq!(p["scopes"].as_array().unwrap().len(), 0);
                assert!(p["expires_at"].is_null());
            }
        }

        #[test]
        fn connected_shape_exposes_no_token_material() {
            let broker = memory_broker();
            let store = pantheon_secrets::oauth::OAuthStore::new(&broker);
            let secret_access = "tok_test_secret_abc123";
            let secret_refresh = "rt_test_secret_def456";
            let expires_at = UNIX_EPOCH + std::time::Duration::from_secs(1_791_000_000); // 2026-10-03T04:00:00Z
            store
                .save(
                    "github",
                    &OAuthToken {
                        access_token: SecretValue::new(secret_access),
                        refresh_token: Some(SecretValue::new(secret_refresh)),
                        expires_at: Some(expires_at),
                        scopes: vec!["read:user".to_string(), "repo".to_string()],
                        token_type: "Bearer".to_string(),
                    },
                )
                .expect("save token");
            let v = status_json(&broker);
            let raw = serde_json::to_string(&v).unwrap();
            // The contract carries presence only: both secret values must be absent.
            assert!(
                !raw.contains(secret_access),
                "access token leaked into status"
            );
            assert!(
                !raw.contains(secret_refresh),
                "refresh token leaked into status"
            );
            assert!(!raw.contains("access_token"), "secret field name leaked");
            let github = v["providers"]
                .as_array()
                .unwrap()
                .iter()
                .find(|p| p["id"] == "github")
                .unwrap();
            assert_eq!(github["connected"], true);
            assert_eq!(github["scopes"], serde_json::json!(["read:user", "repo"]));
            assert_eq!(
                github["expires_at"],
                serde_json::json!("2026-10-03T04:00:00.000Z")
            );
            // Untouched providers stay disconnected.
            let google = v["providers"]
                .as_array()
                .unwrap()
                .iter()
                .find(|p| p["id"] == "google")
                .unwrap();
            assert_eq!(google["connected"], false);
            assert!(google["expires_at"].is_null());
        }
    }
}

pub mod secrets {
    //! Secure secret forms for the dashboard (`/api/secrets`).
    //!
    //! The dashboard half of Pantheon's Secure Vault equivalent. Values are
    //! write-only: they arrive in a password field's JSON body, are stored
    //! through the secrets broker, and are never returned, logged, or echoed
    //! in an error. Listings carry names, scopes, update times and config
    //! references only.
    //!
    //! Auth is the dashboard token, enforced by the gateway before dispatch
    //! for every `/api/*` request, so these endpoints are reachable only
    //! from an authenticated dashboard session, never from a delegated
    //! agent or a plugin, which have no dashboard token and no route here.
    //!
    //! When the broker is unavailable (no durable vault), every write fails
    //! closed with a 500 and nothing is written to config, a log, or `.env`.

    use crate::{bad_json, body_json, err_json, json_ok, App};
    use pantheon_gateway::http::{Request, Response};
    use pantheon_secrets::{
        BotTokenVerifier, ProviderModelsVerifier, SecretCaller, SecretScope, SecretValue,
        SecretsBroker, SecureFormStore, VerifyOutcome,
    };

    fn broker_for(app: &App) -> Result<SecretsBroker, Response> {
        // A broker is built per request, so the backend must be one whose entries
        // a *fresh* broker can see again. The OS keychain cannot enumerate, so
        // with the keychain backend a secret stored by one request reads back as
        // SECRET_NOT_FOUND on the next - which made these tests flake whenever
        // the probe happened to succeed. Unit tests pin the file vault, and
        // PANTHEON_SECRETS_FILE_VAULT=1 forces it too. Otherwise `durable`
        // probes the keychain for real and falls back to the encrypted file
        // vault on headless hosts, instead of committing to a keychain whose
        // first write then fails.
        let force_file = cfg!(test) || std::env::var_os("PANTHEON_SECRETS_FILE_VAULT").is_some();
        let broker = if force_file {
            SecretsBroker::durable_with(&app.data_dir, false)
        } else {
            SecretsBroker::durable(&app.data_dir)
        };
        broker.map_err(|e| {
            err_json(
                500,
                "SECRETS_UNAVAILABLE",
                &format!("secrets broker unavailable: {e}"),
            )
        })
    }

    fn verification_json(outcome: &VerifyOutcome) -> serde_json::Value {
        match outcome {
            VerifyOutcome::Verified => serde_json::json!({"status": "verified"}),
            VerifyOutcome::Failed(reason) => {
                serde_json::json!({"status": "failed", "reason": reason})
            }
            VerifyOutcome::Unavailable(reason) => {
                serde_json::json!({"status": "unavailable", "reason": reason})
            }
        }
    }

    fn parse_scope(body: &serde_json::Value) -> Result<SecretScope, Response> {
        match body.get("scope").and_then(|v| v.as_str()) {
            None => Ok(SecretScope::Custom),
            Some(s) => SecretScope::parse(s).ok_or_else(|| {
                bad_json(&format!(
                    "unknown scope '{s}': use provider, mcp, browser_vault, bot_token or custom"
                ))
            }),
        }
    }

    fn parse_value(body: &serde_json::Value) -> Result<String, Response> {
        let value = body
            .get("value")
            .and_then(|v| v.as_str())
            .ok_or_else(|| bad_json("value must be a string"))?;
        if value.is_empty() {
            return Err(bad_json("value must not be empty"));
        }
        if value.contains('\n') || value.contains('\r') {
            return Err(bad_json("value must be single-line"));
        }
        Ok(value.to_string())
    }

    /// A `base_url` supplied in a request body decides where a stored
    /// provider key is sent as a bearer token. Unlike the operator's configured
    /// provider URL, this value is caller controlled, so it stays behind a
    /// strict public HTTPS check. Without this a token holder
    /// could post `{"base_url":"https://127.0.0.1:9000"}` and receive the
    /// stored key. Configured provider URLs are trusted separately.
    fn provider_verify_url_allowed(base_url: &str) -> Result<(), String> {
        use crate::web_group::link_preview::is_public_ip;

        let parsed =
            url::Url::parse(base_url).map_err(|_| format!("invalid base_url: {base_url}"))?;
        if parsed.scheme() != "https" {
            return Err(format!("base_url must use https, not {}", parsed.scheme()));
        }
        let host = parsed
            .host_str()
            .map(|h| h.trim_start_matches('[').trim_end_matches(']'))
            .filter(|h| !h.is_empty())
            .ok_or_else(|| format!("base_url has no host: {base_url}"))?;
        if let Ok(ip) = host.parse::<std::net::IpAddr>() {
            return if is_public_ip(&ip) {
                Ok(())
            } else {
                Err(format!("base_url host is not public: {host}"))
            };
        }
        let port = parsed.port_or_known_default().unwrap_or(443);
        use std::net::ToSocketAddrs;
        let addrs = (host, port)
            .to_socket_addrs()
            .map_err(|e| format!("cannot resolve {host}: {e}"))?;
        let mut any = false;
        for addr in addrs {
            any = true;
            if !is_public_ip(&addr.ip()) {
                return Err(format!("base_url resolves to a private address: {host}"));
            }
        }
        if any {
            Ok(())
        } else {
            Err(format!("base_url resolves to no address: {host}"))
        }
    }

    /// Stands in for a verifier whose target URL was refused: reports the
    /// refusal without any network request.
    struct RefusedVerifier(String);

    impl pantheon_secrets::Verifier for RefusedVerifier {
        fn verify(&self, _value: &pantheon_secrets::SecretValue) -> VerifyOutcome {
            VerifyOutcome::Failed(format!("verification refused: {}", self.0))
        }
    }

    fn verifier_for(
        scope: SecretScope,
        base_url: Option<&str>,
    ) -> Option<Box<dyn pantheon_secrets::Verifier>> {
        match scope {
            SecretScope::Provider => base_url.map(|u| match provider_verify_url_allowed(u) {
                Ok(()) => Box::new(ProviderModelsVerifier {
                    base_url: u.to_string(),
                }) as Box<dyn pantheon_secrets::Verifier>,
                Err(reason) => {
                    Box::new(RefusedVerifier(reason)) as Box<dyn pantheon_secrets::Verifier>
                }
            }),
            SecretScope::BotToken => Some(Box::new(BotTokenVerifier)),
            _ => None,
        }
    }

    /// `GET /api/secrets`: names, scopes, update times, config references.
    /// Values are never included, not even masked prefixes.
    pub fn list(app: &App) -> Response {
        let broker = match broker_for(app) {
            Ok(b) => b,
            Err(r) => return r,
        };
        let store = SecureFormStore::new(&broker, &app.data_dir);
        let config_text =
            std::fs::read_to_string(app.data_dir.join("config.toml")).unwrap_or_default();
        let refs = SecureFormStore::references(&config_text);
        let (_, warnings) = broker.names_with_warnings();
        let secrets: Vec<serde_json::Value> = store
            .list()
            .into_iter()
            .map(|e| {
                serde_json::json!({
                    "name": e.name,
                    "scope": e.scope.as_str(),
                    "updated_at": e.updated_at,
                    "present": e.present,
                    "used_by": refs.get(&e.name).cloned().unwrap_or_default(),
                })
            })
            .collect();
        json_ok(serde_json::json!({"secrets": secrets, "warnings": warnings}))
    }

    /// `POST /api/secrets`: `{name, scope?, value, base_url?}`. Saves via
    /// the broker, verifies, and reports the outcome. The value is never
    /// returned or echoed.
    pub fn save(app: &App, req: &Request) -> Response {
        let body = match body_json(req) {
            Ok(v) => v,
            Err(r) => return r,
        };
        let name = match body.get("name").and_then(|v| v.as_str()) {
            Some(n) if !n.trim().is_empty() => n.trim().to_string(),
            _ => return bad_json("name must be a non-empty string"),
        };
        let scope = match parse_scope(&body) {
            Ok(s) => s,
            Err(r) => return r,
        };
        let value = match parse_value(&body) {
            Ok(v) => v,
            Err(r) => return r,
        };
        let base_url = body.get("base_url").and_then(|v| v.as_str());
        let broker = match broker_for(app) {
            Ok(b) => b,
            Err(r) => return r,
        };
        let store = SecureFormStore::new(&broker, &app.data_dir);
        let verifier = verifier_for(scope, base_url);
        let outcome = store.save(
            SecretCaller::UserSession,
            &name,
            scope,
            SecretValue::new(value),
            verifier.as_deref(),
        );
        match outcome {
            Ok(saved) => json_ok(serde_json::json!({
                "saved": true,
                "name": name,
                "scope": scope.as_str(),
                "verification": verification_json(&saved.verification),
            })),
            Err(e) => err_json(
                500,
                "SECRET_SAVE_FAILED",
                &format!("secret could not be saved: {e}"),
            ),
        }
    }

    /// `POST /api/secrets/:name/rotate`: `{value, base_url?}`. Requires an
    /// existing secret; config keeps naming it, so no config edit is needed.
    pub fn rotate(app: &App, req: &Request, name: &str) -> Response {
        let body = match body_json(req) {
            Ok(v) => v,
            Err(r) => return r,
        };
        let value = match parse_value(&body) {
            Ok(v) => v,
            Err(r) => return r,
        };
        let base_url = body.get("base_url").and_then(|v| v.as_str());
        let broker = match broker_for(app) {
            Ok(b) => b,
            Err(r) => return r,
        };
        let store = SecureFormStore::new(&broker, &app.data_dir);
        let scope = store
            .list()
            .into_iter()
            .find(|e| e.name == name)
            .map(|e| e.scope)
            .unwrap_or(SecretScope::Custom);
        let verifier = verifier_for(scope, base_url);
        let outcome = store.rotate(
            SecretCaller::UserSession,
            name,
            SecretValue::new(value),
            verifier.as_deref(),
        );
        match outcome {
            Ok(saved) => json_ok(serde_json::json!({
                "saved": true,
                "name": name,
                "scope": scope.as_str(),
                "verification": verification_json(&saved.verification),
            })),
            Err(e) => err_json(
                500,
                "SECRET_ROTATE_FAILED",
                &format!("secret could not be rotated: {e}"),
            ),
        }
    }

    /// `DELETE /api/secrets/:name`.
    pub fn delete(app: &App, name: &str) -> Response {
        let broker = match broker_for(app) {
            Ok(b) => b,
            Err(r) => return r,
        };
        let store = SecureFormStore::new(&broker, &app.data_dir);
        match store.delete(SecretCaller::UserSession, name) {
            Ok(()) => json_ok(serde_json::json!({"deleted": true, "name": name})),
            Err(e) => err_json(
                500,
                "SECRET_DELETE_FAILED",
                &format!("secret could not be deleted: {e}"),
            ),
        }
    }

    /// `POST /api/secrets/:name/verify`: `{base_url?}`. Verifies the stored
    /// value without returning it. Absent secrets 404.
    pub fn verify(app: &App, req: &Request, name: &str) -> Response {
        let body = match body_json(req) {
            Ok(v) => v,
            Err(r) => return r,
        };
        let base_url = body.get("base_url").and_then(|v| v.as_str());
        let broker = match broker_for(app) {
            Ok(b) => b,
            Err(r) => return r,
        };
        let Some(value) = broker.inject(name).ok().flatten() else {
            return err_json(404, "SECRET_NOT_FOUND", "no secret with that name");
        };
        let store = SecureFormStore::new(&broker, &app.data_dir);
        let scope = store
            .list()
            .into_iter()
            .find(|e| e.name == name)
            .map(|e| e.scope)
            .unwrap_or(SecretScope::Custom);
        let verifier = verifier_for(scope, base_url);
        let outcome = match verifier {
            Some(v) => v.verify(&value),
            None => match pantheon_secrets::default_verifier(scope) {
                Some(v) => v.verify(&value),
                None => VerifyOutcome::Unavailable(
                    "no verification check for this secret type".to_string(),
                ),
            },
        };
        json_ok(serde_json::json!({
            "name": name,
            "verification": verification_json(&outcome),
        }))
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::collections::HashMap;
        use std::path::PathBuf;
        use std::sync::atomic::{AtomicU64, Ordering};

        static SEQ: AtomicU64 = AtomicU64::new(0);

        fn test_app() -> (App, PathBuf) {
            let n = SEQ.fetch_add(1, Ordering::SeqCst);
            let dir = std::env::temp_dir().join(format!(
                "pantheon-dashboard-secrets-test-{}-{}",
                std::process::id(),
                n
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("create temp data dir");
            let app = App {
                data_dir: dir.clone(),
                token: "test-token".to_string(),
                bind: "127.0.0.1".to_string(),
                bind_all: false,
                on_approval: None,
                send_locks: Default::default(),
                ui_action_locks: Default::default(),
                turn_children: Default::default(),
                swarm: crate::swarm::orchestrator_for(&dir),
                desktop: Default::default(),
            };
            (app, dir)
        }

        fn json_req(method: &str, path: &str, body: &str) -> Request {
            Request {
                method: method.to_string(),
                path: path.to_string(),
                query: HashMap::new(),
                headers: HashMap::new(),
                body: body.as_bytes().to_vec(),
            }
        }

        fn status_of(resp: &Response) -> u16 {
            match resp {
                Response::Buffered { status, .. } => *status,
                _ => panic!("expected a buffered response"),
            }
        }

        fn body_of(resp: &Response) -> String {
            match resp {
                Response::Buffered { body, .. } => String::from_utf8_lossy(body).into_owned(),
                _ => panic!("expected a buffered response"),
            }
        }

        #[test]
        fn save_list_delete_round_trip_never_returns_value() {
            let (app, dir) = test_app();
            let resp = crate::dispatch(
                &app,
                &json_req(
                    "POST",
                    "/api/secrets",
                    r#"{"name":"DASH_TEST_KEY","scope":"custom","value":"super-secret-123"}"#,
                ),
            );
            assert_eq!(status_of(&resp), 200, "{}", body_of(&resp));
            assert!(!body_of(&resp).contains("super-secret-123"));
            let resp = crate::dispatch(&app, &json_req("GET", "/api/secrets", ""));
            assert_eq!(status_of(&resp), 200);
            let body = body_of(&resp);
            assert!(body.contains("DASH_TEST_KEY"));
            assert!(!body.contains("super-secret-123"));
            let resp = crate::dispatch(&app, &json_req("DELETE", "/api/secrets/DASH_TEST_KEY", ""));
            assert_eq!(status_of(&resp), 200);
            let resp = crate::dispatch(&app, &json_req("GET", "/api/secrets", ""));
            assert!(!body_of(&resp).contains("DASH_TEST_KEY"));
            let _ = std::fs::remove_dir_all(&dir);
        }

        /// A request-supplied `base_url` must not receive a stored provider
        /// key: a loopback listener that stands in for an
        /// attacker host sees no request at all, and the verify result
        /// reports the refusal.
        #[test]
        fn verify_refuses_to_send_a_stored_key_to_a_request_url() {
            let (app, dir) = test_app();
            let resp = crate::dispatch(
                &app,
                &json_req(
                    "POST",
                    "/api/secrets",
                    r#"{"name":"SEC04_KEY","scope":"provider","value":"sk-SEC04-STORED"}"#,
                ),
            );
            assert_eq!(status_of(&resp), 200, "{}", body_of(&resp));
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let port = listener.local_addr().unwrap().port();
            for base in [
                format!("http://127.0.0.1:{port}"),
                format!("https://127.0.0.1:{port}"),
                "http://example.com".to_string(),
                "ftp://example.com".to_string(),
            ] {
                let body = format!(r#"{{"base_url":"{base}"}}"#);
                let resp = crate::dispatch(
                    &app,
                    &json_req("POST", "/api/secrets/SEC04_KEY/verify", &body),
                );
                let text = body_of(&resp);
                assert!(text.contains("refused"), "{base}: {text}");
                assert!(!text.contains("sk-SEC04-STORED"));
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
            assert!(
                listener.accept().is_err(),
                "the stored key's verifier connected to a request-supplied URL"
            );
            let _ = crate::dispatch(&app, &json_req("DELETE", "/api/secrets/SEC04_KEY", ""));
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn rotate_requires_existing_and_verify_reports_local_shape() {
            let (app, dir) = test_app();
            let resp = crate::dispatch(
                &app,
                &json_req("POST", "/api/secrets/MISSING/rotate", r#"{"value":"x"}"#),
            );
            assert_ne!(status_of(&resp), 200);
            let _ = crate::dispatch(
                &app,
                &json_req(
                    "POST",
                    "/api/secrets",
                    r#"{"name":"BROWSER_VAULT","scope":"browser_vault","value":"long-enough-vault-key-123"}"#,
                ),
            );
            let resp = crate::dispatch(
                &app,
                &json_req("POST", "/api/secrets/BROWSER_VAULT/verify", ""),
            );
            assert_eq!(status_of(&resp), 200, "{}", body_of(&resp));
            assert!(body_of(&resp).contains("verified"));
            assert!(!body_of(&resp).contains("long-enough-vault-key-123"));
            let resp = crate::dispatch(
                &app,
                &json_req(
                    "POST",
                    "/api/secrets/BROWSER_VAULT/rotate",
                    r#"{"value":"another-long-enough-key-456"}"#,
                ),
            );
            assert_eq!(status_of(&resp), 200, "{}", body_of(&resp));
            assert!(!body_of(&resp).contains("another-long-enough-key-456"));
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn save_rejects_empty_and_multiline_values() {
            let (app, dir) = test_app();
            for body in [
                r#"{"name":"X","value":""}"#,
                r#"{"name":"X","value":"line1\nline2"}"#,
                r#"{"name":"X","scope":"nope","value":"v"}"#,
            ] {
                let resp = crate::dispatch(&app, &json_req("POST", "/api/secrets", body));
                assert_eq!(status_of(&resp), 400, "{body} -> {}", body_of(&resp));
            }
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}

pub mod logins {
    //! Website-login credential manager for `<data_dir>/logins.json` +
    //! `<data_dir>/logins.env`.
    //!
    //! Mirrors the `.env` key manager's contract ([`super::env`]): values are
    //! write-only from the UI, `GET` returns masked placeholders (`••••`)
    //! never secret material, not even partial - and writes take a two-phase
    //! confirm (preview first, `confirm: true` to apply). Passwords live in
    //! `logins.env` (never in `.env`, so they don't surface in the env key
    //! list); site/username metadata lives in `logins.json`. The server logs
    //! nothing per request at all.

    use crate::{bad_json, body_json, err_json, json_ok, App};
    use pantheon_gateway::http::{Request, Response};
    use pantheon_secrets::LoginStore;

    fn store_for(app: &App) -> LoginStore {
        LoginStore::open(&app.data_dir)
    }

    /// `GET /api/logins`: every login masked - `{id, site, username,
    /// password: "••••"}`. Passwords never leave the server.
    pub fn list(app: &App) -> Response {
        let logins = match store_for(app).list() {
            Ok(l) => l,
            Err(e) => return err_json(500, "LOGINS", &format!("read logins: {e}")),
        };
        let logins: Vec<serde_json::Value> = logins.iter().map(|c| c.masked()).collect();
        json_ok(serde_json::json!({ "logins": logins }))
    }

    fn req_str(body: &serde_json::Value, key: &str) -> Option<String> {
        body.get(key)
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    }

    /// `POST /api/logins`: `{site, username, password, confirm?}`. Without
    /// `confirm` returns the name-only preview (the id that would be
    /// created); with it, creates. The password is write-only: it appears in
    /// no response, ever.
    pub fn create(app: &App, req: &Request) -> Response {
        let body = match body_json(req) {
            Ok(v) => v,
            Err(r) => return r,
        };
        let site = req_str(&body, "site");
        let username = req_str(&body, "username");
        let password = body
            .get("password")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        let (Some(site), Some(username), Some(password)) = (site, username, password) else {
            return bad_json("site, username, and password are required");
        };
        if password.contains('\n') || password.contains('\r') {
            return bad_json("password must be single-line");
        }
        let confirm = body
            .get("confirm")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let store = store_for(app);
        if !confirm {
            return json_ok(serde_json::json!({
                "preview": true,
                "site": site,
                "username": username,
                "note": "password is write-only and shown here as nothing at all. Resubmit with confirm=true to create",
            }));
        }
        match store.create(&site, &username, &password) {
            Ok(cred) => json_ok(serde_json::json!({
                "ok": true,
                "login": cred.masked(),
            })),
            Err(e) => err_json(500, "LOGINS", &format!("create login: {e}")),
        }
    }

    /// `PUT /api/logins/:id`: `{username?, password?, confirm?}`. At least
    /// one of username/password. Two-phase like create: without `confirm`,
    /// previews which fields would change.
    pub fn update(app: &App, id: &str, req: &Request) -> Response {
        let body = match body_json(req) {
            Ok(v) => v,
            Err(r) => return r,
        };
        let username = req_str(&body, "username");
        let site = req_str(&body, "site");
        let password = body
            .get("password")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .filter(|s| !s.is_empty());
        if username.is_none() && site.is_none() && password.is_none() {
            return bad_json("nothing to update: supply site, username and/or password");
        }
        if let Some(p) = &password {
            if p.contains('\n') || p.contains('\r') {
                return bad_json("password must be single-line");
            }
        }
        let confirm = body
            .get("confirm")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let store = store_for(app);
        match store.get(id) {
            Ok(None) => return err_json(404, "NOT_FOUND", "no such login"),
            Err(e) => return err_json(500, "LOGINS", &format!("read logins: {e}")),
            Ok(Some(_)) => {}
        }
        if !confirm {
            return json_ok(serde_json::json!({
                "preview": true,
                "id": id,
                "change_site": site.is_some(),
                "change_username": username.is_some(),
                "change_password": password.is_some(),
                "note": "password is write-only. Resubmit with confirm=true to apply",
            }));
        }
        match store.update(
            id,
            site.as_deref(),
            username.as_deref(),
            password.as_deref(),
        ) {
            Ok(cred) => json_ok(serde_json::json!({
                "ok": true,
                "login": cred.masked(),
            })),
            Err(e) => err_json(500, "LOGINS", &format!("update login: {e}")),
        }
    }

    /// `DELETE /api/logins/:id`: removes the metadata row and its vault
    /// password. 404 when unknown.
    pub fn delete(app: &App, id: &str) -> Response {
        match store_for(app).delete(id) {
            Ok(true) => json_ok(serde_json::json!({ "ok": true, "deleted": id })),
            Ok(false) => err_json(404, "NOT_FOUND", "no such login"),
            Err(e) => err_json(500, "LOGINS", &format!("delete login: {e}")),
        }
    }
}
