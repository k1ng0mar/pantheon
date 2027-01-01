pub mod setup {
    //! `pantheon setup`: first-run configuration wizard.
    //!
    //! A fresh TUI install offers Recommended setup, Full walk, or Set up
    //! later. Later writes the minimal config without an agent. The interactive
    //! spine asks for provider, key, model, and an explicit Direct/SSH terminal;
    //! Full walk continues through Tools and optional integrations. Scripted
    //! setup can preset every answer with flags and never blocks on stdin. A
    //! missing terminal answer is refused rather than silently defaulted.
    //!
    //! Provider-backed groups (web search, browser, STT, TTS, memory)
    //! enumerate the owning crate's registry, so each picker lists every
    //! implemented backend with its auth requirement (API key / keyless /
    //! self-hosted / local binary). The choices land in `[websearch]`,
    //! `[browser]`, `[stt]`, `[tts]`, `[memory]`; the runtime builds each
    //! backend from the same registry, so a pick here is always one the
    //! runtime can honor.
    //!
    //! Secrets: the wizard only asks for the ENV VAR NAME, never the value.

    use crate::config::{Config, FallbackEntry, MemorySection, ModelSection};
    use crate::setup_providers::{self, ProviderAnswer, ProviderMeta};
    use pantheon_api::config::{
        BrowserSection, ComputerUseSection, McpSection, McpServerEntry, ToolGroup, ToolsSection,
        VoiceSection,
    };
    use std::collections::HashMap;
    use std::io::BufRead;
    use std::io::IsTerminal;
    use std::path::Path;

    // Helpers in this parent module can run while the TUI holds a drawn
    // frame (notably the commit wait), so their output must use the same
    // collector as the wizard module. Outside an active TUI setup these
    // macros preserve the normal scripted stdout/stderr behavior.
    macro_rules! println {
        () => {
            crate::prompt::setup_log("")
        };
        ($($arg:tt)*) => {
            crate::prompt::setup_log(format!($($arg)*))
        };
    }
    macro_rules! eprintln {
        () => {
            crate::prompt::setup_error("")
        };
        ($($arg:tt)*) => {
            crate::prompt::setup_error(format!($($arg)*))
        };
    }

    /// `None` on EOF: a closed stdin must end the prompt, not spin a
    /// required-field loop forever on empty answers (complaint 52).
    fn prompt_opt(line: &str, default: Option<&str>) -> Option<String> {
        match default {
            Some(d) => print!("{line} [{d}]: "),
            None => print!("{line}: "),
        }
        use std::io::Write;
        let _ = std::io::stdout().flush();
        let mut buf = String::new();
        match std::io::stdin().lock().read_line(&mut buf) {
            Ok(0) | Err(_) => return None,
            Ok(_) => {}
        }
        let answer = buf.trim();
        Some(if answer.is_empty() {
            default.unwrap_or("").to_string()
        } else {
            answer.to_string()
        })
    }

    fn prompt(line: &str, default: Option<&str>) -> String {
        prompt_opt(line, default).unwrap_or_else(|| default.unwrap_or("").to_string())
    }

    fn confirm(question: &str, default_yes: bool) -> bool {
        let d = if default_yes { "Y/n" } else { "y/N" };
        let a = prompt(&format!("{question} ({d})"), None);
        match a.to_ascii_lowercase().as_str() {
            "y" | "yes" => true,
            "n" | "no" => false,
            _ => default_yes,
        }
    }

    /// One wizard step, pre-settable from flags. `Some` values skip the prompt.
    #[derive(Debug, Default, Clone)]
    pub struct SetupAnswers {
        pub provider: Option<String>,
        pub model: Option<String>,
        pub api_key_env: Option<String>,
        /// True only when this wizard run wrote the key to `.env` at key
        /// entry. Review uses this to avoid claiming a pre-existing
        /// environment variable was persisted by setup.
        pub key_written: bool,
        pub fallback_provider: Option<String>,
        pub fallback_model: Option<String>,
        /// Tool groups from the Tools screen. `None` = the screen never ran;
        /// treated as all enabled (absent = enabled).
        pub tools: Option<Vec<ToolGroup>>,
        /// Provider answers, written to `[websearch]`, `[browser]`,
        /// `[stt]`/`[tts]`, `[memory]`, `[computer_use]`. `None` = the screen
        /// never ran; the non-interactive path resolves the recommended
        /// provider.
        pub websearch: Option<ProviderAnswer>,
        pub browser: Option<ProviderAnswer>,
        pub stt: Option<ProviderAnswer>,
        pub tts: Option<ProviderAnswer>,
        pub memory: Option<ProviderAnswer>,
        pub computer: Option<ProviderAnswer>,
        /// A raw API key, for scripting setup. Never written to config.toml:
        /// it goes into `<data_dir>/.env` under `api_key_env` (or a derived
        /// `PANTHEON_KEY_<PROVIDER>` name) and the config stores only the name.
        pub key: Option<String>,
        /// A custom endpoint the wizard's provider picker collected. Written
        /// to `[custom_providers.<name>]` on the same save path `pantheon
        /// provider add` uses, so a custom endpoint set up in the wizard is
        /// durable - not a string only the wizard remembers. `None` = the
        /// Custom row was never picked.
        pub custom_provider: Option<CustomProviderSpec>,
        /// Explicit Direct/SSH backend from the wizard's terminal screen.
        /// Written to `[terminal]`; `None` = the screen never ran, so an
        /// existing section is kept. A fresh interactive setup must collect
        /// an explicit choice rather than inferring Direct from absence.
        pub terminal_backend: Option<String>,
        /// SSH host/port from the same screen. The host is required for SSH;
        /// the port is optional and uses the SSH client's default when absent.
        pub terminal_ssh_host: Option<String>,
        pub terminal_ssh_port: Option<u16>,
        /// Tool groups the wizard's Skip row left unconfigured. The wizard
        /// already removed them from `tools`, so no section is written and
        /// the runtime never registers them; this is the done-summary
        /// record. The flags path leaves it empty.
        pub skipped_tools: Vec<ToolGroup>,
        /// Per-backend voice skips from the wizard. STT and TTS share the
        /// Voice tool group, so the group toggle cannot express "STT
        /// skipped, TTS configured": a skipped backend resolves to nothing
        /// here instead of the recommended default. The flags path leaves
        /// these false.
        pub skipped_stt: bool,
        pub skipped_tts: bool,
        /// MCP servers from the wizard's Extensions screen, as
        /// `(name, entry)` pairs - the single seam where hand-typed and
        /// (later) catalog-backed servers meet. Written to
        /// `[mcp.servers.<name>]`, using the same `enabled` flags the
        /// config/dashboard/app toggles use: the config document is the
        /// only source of truth, never a parallel wizard-side file.
        /// Empty = the screen never ran, nothing was added, or the user
        /// skipped extensions. The flags path leaves it empty.
        pub mcp_servers: Vec<(String, McpServerEntry)>,
        /// Third-party skill dependencies skipped at install-or-skip time.
        /// Written to `[skill_deps].skipped` so `pantheon doctor` can report
        /// the gap on later runs. The wizard's screen fills this in; a piped
        /// (non-terminal) setup detects everything and records the missing
        /// ids without prompting or installing.
        pub skill_deps_skipped: Vec<String>,
        /// The TUI wizard already asked every screen. `run_setup` must
        /// never drop to stdin prompts for a cancelled/skipped screen
        /// (complaint 52): a missing answer resolves to the recommended
        /// row silently, exactly as the wizard's Esc contract promises.
        pub from_wizard: bool,
    }

    /// A custom model endpoint collected by the wizard's provider picker:
    /// everything needed to persist a `[custom_providers.<name>]` row.
    #[derive(Debug, Clone, Default)]
    pub struct CustomProviderSpec {
        /// Table name under `[custom_providers]` (the wizard uses "custom").
        pub name: String,
        /// Display name the composer shows. The wizard asks for it and
        /// refuses to finish without one: a custom endpoint with no name
        /// used to fall back to "Custom endpoint (custom)", which is
        /// indistinguishable once there are two of them.
        pub label: String,
        /// Full base URL, no trailing slash.
        pub base_url: String,
        /// Wire format: `openai` or `anthropic`.
        pub api_mode: String,
        /// Env var holding the API key. Never the key itself.
        pub key_env: Option<String>,
    }

    /// Persist one wizard-collected custom endpoint row into an in-memory
    /// config. The wizard only adds a row; existing rows are preserved, and
    /// models the operator already named on this endpoint are kept, so a
    /// re-pick doesn't empty its model list (mirrors `upsert_custom_row`,
    /// which the wizard cannot use: it would write the file before the
    /// review screen). An empty label stores `None`, never `Some("")`.
    pub(crate) fn insert_custom_row(cfg: &mut Config, spec: &CustomProviderSpec) {
        let models = cfg
            .custom_providers
            .get(&spec.name)
            .map(|s| s.models.clone())
            .unwrap_or_default();
        let label = {
            let trimmed = spec.label.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        };
        cfg.custom_providers.insert(
            spec.name.clone(),
            crate::config::CustomProviderSection {
                label,
                base_url: spec.base_url.clone(),
                api_mode: spec.api_mode.clone(),
                key_env: spec.key_env.clone(),
                models,
            },
        );
    }

    /// Run the wizard. `stdin` is only touched for missing interactive answers.
    ///
    /// Provider, model, and terminal transport are the user's choices.
    /// `--provider` + `--model` select the scripted, no-stdin resolution for
    /// provider groups and review; a fresh scripted run also needs an explicit
    /// `terminal_backend` answer. A missing terminal answer is refused rather
    /// than defaulted to Direct, so scripts never block or silently widen execution.
    pub fn run_setup(data_dir: &Path, answers: SetupAnswers) -> Config {
        run_setup_impl(data_dir, answers, None)
    }

    /// TUI commit path: run quietly on the same thread as the drawn wait and
    /// return any failure to the drawn Review. Scripted callers keep
    /// `run_setup`'s output/exit behavior unchanged.
    pub fn run_setup_wizard(data_dir: &Path, mut answers: SetupAnswers) -> Result<Config, String> {
        answers.from_wizard = true;
        let mut error = None;
        let cfg = run_setup_impl(data_dir, answers, Some(&mut error));
        match error {
            Some(message) => Err(message),
            None => Ok(cfg),
        }
    }

    fn run_setup_impl(
        data_dir: &Path,
        answers: SetupAnswers,
        wizard_error: Option<&mut Option<String>>,
    ) -> Config {
        let quiet = answers.from_wizard && wizard_error.is_some();
        // The TUI commit must never print into the held alternate-screen
        // frame. These function-local macros preserve every scripted call
        // site while suppressing output only for the drawn wizard commit.
        macro_rules! println {
            ($($arg:tt)*) => {
                if !quiet {
                    std::println!($($arg)*);
                }
            };
        }
        macro_rules! eprintln {
            ($($arg:tt)*) => {
                if !quiet {
                    std::eprintln!($($arg)*);
                }
            };
        }
        // Provider registries are shared with the runtime, but a stale or
        // hand-edited answer must still fail as a drawn Review error rather
        // than terminating the whole TUI. Scripted callers retain exit 2.
        macro_rules! provider_answer {
            ($expr:expr) => {
                match $expr {
                    Ok(answer) => answer,
                    Err(message) => {
                        if let Some(slot) = wizard_error {
                            *slot = Some(message);
                            return Config::default();
                        }
                        eprintln!("setup: {message}");
                        std::process::exit(2);
                    }
                }
            };
        }

        // Provider and model named (and non-empty) outside the wizard =
        // scripted, non-interactive. The wizard has its own Review
        // screen, so it shares the no-stdin resolution below without
        // being a scripted run. Fresh setup validates the terminal separately.
        let scripted = !answers.from_wizard
            && answers
                .provider
                .as_deref()
                .is_some_and(|p| !p.trim().is_empty())
            && answers
                .model
                .as_deref()
                .is_some_and(|m| !m.trim().is_empty());
        // Wizard and scripted runs share the no-stdin resolution:
        // missing answers take the recommended row silently.
        let non_interactive = answers.from_wizard || scripted;
        println!("pantheon setup");
        println!("  data dir: {}", data_dir.display());
        println!();

        // 1. Model + fallback. Pantheon does not pick a provider or model on
        // the user's behalf: with no flag this prompts, and an empty answer
        // leaves the section unset rather than guessing at a local runtime.
        let provider = answers.provider.clone().unwrap_or_else(|| {
            if answers.from_wizard {
                String::new()
            } else {
                prompt("Default provider (catalog id, URL, or 'local')", None)
            }
        });
        let model = answers.model.clone().unwrap_or_else(|| {
            if answers.from_wizard {
                String::new()
            } else {
                prompt("Default model", None)
            }
        });
        let api_key_env = answers.api_key_env.clone().unwrap_or_else(|| {
            if non_interactive {
                // Scripted: no key env was named, so none is recorded
                // (a raw --key still derives its env name below).
                String::new()
            } else {
                prompt("Env var holding the API key (empty = none)", Some(""))
            }
        });
        // A raw key needs a name to live under. Derive one from the provider
        // using the same convention `pantheon model` uses, so a scripted setup
        // and a wizard run agree on where the key is read from later.
        //
        // A URL is an endpoint, not an id: sanitizing `http://127.0.0.1:8015/v1`
        // produced `HTTP___127_0_0_1_8015_V1`, which doctor's own UPPER_SNAKE
        // check then rejected. A custom endpoint gets one stable name instead.
        let raw_key = answers.key.clone().filter(|k| !k.trim().is_empty());
        let api_key_env = match (api_key_env.is_empty(), raw_key.is_some()) {
            (true, true) => {
                if looks_like_url(&provider) {
                    "PANTHEON_KEY_CUSTOM".to_string()
                } else {
                    format!(
                        "PANTHEON_KEY_{}",
                        crate::config::sanitize_env_suffix(&provider)
                    )
                }
            }
            _ => api_key_env,
        };
        // Fallback chains live under `pantheon fallback` - setup never
        // prompts for one. A pre-filled answer is still honored.
        let mut fallbacks = Vec::new();
        // Both halves must be pre-filled; there is no prompt here by design.
        if let (Some(fp), Some(fm)) = (
            answers.fallback_provider.clone(),
            answers.fallback_model.clone(),
        ) {
            if !fp.is_empty() && !fm.is_empty() {
                fallbacks.push(FallbackEntry {
                    provider: fp,
                    model: fm,
                    key_env: None,
                });
            }
        }

        // 2. Provider-backed tool groups. One kind-driven flow serves web
        // search, browser, STT, TTS, and memory: the rows come from the
        // owning crate's registry, the follow-ups from the provider kind
        // (keyless / cloud key env / self-hosted URL / local detect+install).
        // A pre-set answer (flag, wizard) is validated against the registry;
        // otherwise the recommended provider is offered and stdin confirms.
        // A disabled tool group resolves to nothing: the section is not
        // written and the runtime never registers the tools.
        let group_on = |g: ToolGroup| {
            answers
                .tools
                .as_ref()
                .map(|t| t.contains(&g))
                .unwrap_or(true)
        };
        let websearch = provider_answer!(resolve_provider(
            non_interactive,
            "web search",
            setup_providers::websearch_providers(),
            answers.websearch.clone(),
            group_on(ToolGroup::WebSearch),
            data_dir,
            None,
        ));
        let browser = provider_answer!(resolve_provider(
            non_interactive,
            "browser",
            setup_providers::browser_providers(),
            answers.browser.clone(),
            group_on(ToolGroup::Browser),
            data_dir,
            None,
        ));
        let (stt, tts) = if group_on(ToolGroup::Voice) {
            // A wizard-skipped backend resolves to nothing - never the
            // recommended default. Without this gate, "STT skipped, TTS
            // configured" would still write a recommended [stt] section the
            // user explicitly declined.
            let stt = if answers.skipped_stt {
                None
            } else {
                provider_answer!(resolve_provider(
                    non_interactive,
                    "STT",
                    setup_providers::stt_providers(),
                    answers.stt.clone(),
                    true,
                    data_dir,
                    None,
                ))
            };
            let tts = if answers.skipped_tts {
                None
            } else {
                provider_answer!(resolve_provider(
                    non_interactive,
                    "TTS",
                    setup_providers::tts_providers(),
                    answers.tts.clone(),
                    true,
                    data_dir,
                    None,
                ))
            };
            (stt, tts)
        } else {
            (None, None)
        };
        // Memory: the existing selection file wins when no flag or wizard
        // answer overrode it (setup never silently downgrades a working
        // backend).
        let existing = load_backend_selection(data_dir);
        let memory = if !group_on(ToolGroup::Memory) {
            None
        } else if let Some(a) = answers.memory.clone() {
            Some(provider_answer!(validated_answer(
                "memory",
                &setup_providers::memory_providers(data_dir),
                a,
            )))
        } else if existing.name != "native" {
            Some(ProviderAnswer {
                id: existing.name.clone(),
                ..Default::default()
            })
        } else if non_interactive {
            recommended_answer(&setup_providers::memory_providers(data_dir))
        } else {
            default_or_prompt(
                "memory",
                setup_providers::memory_providers(data_dir),
                data_dir,
                Some("bring your own memory system: `pantheon memory backend scaffold NAME [http|stdio]` lists it here"),
            )
        };
        // Computer use: one driver today (cua-driver). A disabled group
        // resolves to nothing: no section is written and the runtime never
        // spawns the driver.
        let computer = provider_answer!(resolve_provider(
            non_interactive,
            "computer use",
            setup_providers::computer_providers(),
            answers.computer.clone(),
            group_on(ToolGroup::ComputerUse),
            data_dir,
            None,
        ));

        // Skill dependencies: third-party packages the skill library needs.
        // On a terminal the user gets the install-or-skip screen; on a pipe
        // setup only detects and records the missing ids, so a scripted setup
        // never installs behind the user's back.
        let skill_deps_skipped = if answers.from_wizard {
            answers.skill_deps_skipped.clone()
        } else if !non_interactive && std::io::stdin().is_terminal() {
            pantheon_doctor::skill_deps::run_skill_deps_screen(
                &mut |line: &str| println!("pantheon: {line}"),
                &mut |q: &str, d: bool| Some(confirm(q, d)),
                &mut pantheon_doctor::skill_deps::shell_install,
                &crate::setup_providers::detect_binary,
            )
        } else {
            pantheon_doctor::skill_deps::detect_all_skipped(&crate::setup_providers::detect_binary)
        };

        let fresh = Config {
            runtime: None,
            agent: None,
            model: Some(ModelSection {
                reasoning_budget: None,
                provider,
                model,
                api_key_env: if api_key_env.is_empty() {
                    None
                } else {
                    Some(api_key_env)
                },
                fallbacks,
                reasoning: None,
                timeout_ms: None,
                depth_directives: None,
            }),
            judge: None,
            embeddings: None,
            image: None,
            image_providers: Default::default(),
            search_synthesis: None,
            browser: browser.as_ref().map(browser_section),
            computer_use: computer.as_ref().map(|a| ComputerUseSection {
                driver: Some(a.id.clone()),
                binary: None,
            }),
            egress: None,
            admin: None,
            routing: None,
            websearch: websearch.as_ref().map(|a| crate::config::WebsearchSection {
                enabled: Some(true),
                provider: Some(a.id.clone()),
                api_key_secret: a.key_env.clone(),
                // Per-provider, never global: the picked provider's URL is
                // stored under its own id, so a later provider switch
                // cannot send another provider's calls to this host.
                base_url: None,
                base_urls: a
                    .url
                    .clone()
                    .map(|u| [(a.id.clone(), u)].into_iter().collect())
                    .unwrap_or_default(),
                max_results: None,
            }),
            verify: None,
            limits: None,
            auth: None,
            mcp: mcp_section(&answers.mcp_servers),
            vision: None,
            scheduled: None,
            mcp_synthesis: None,
            compression: None,
            title_gen: None,
            stt: stt.as_ref().map(voice_section),
            tts: tts.as_ref().map(voice_section),
            // Setup never picks a permission mode: a fresh install starts on
            // the conservative `Ask` default, and the operator opts into
            // `smart` or `allow_all` afterwards.
            permission_mode: None,
            memory: memory_section(&memory),
            server: Some(crate::config::ServerSection {
                port: crate::config::DEFAULT_SERVE_PORT,
                host: crate::config::DEFAULT_SERVE_HOST.into(),
            }),
            custom_providers: Default::default(),
            agents: Default::default(),
            secrets: None,
            retention: None,
            push: None,
            tui: None,
            reflect: None,
            extraction: None,
            planner: None,
            rerank: None,
            consolidation: None,
            nightly: None,
            // Nightly repair phase: not configured by the wizard. Absent
            // keeps LLM diagnosis off - the phase still runs
            // deterministically (bounded retry, then disable/pause +
            // escalate) inside an enabled nightly pass; pinning `[repair]`
            // only adds repair-model diagnosis.
            repair: None,
            temporal: None,
            budget: None,
            loops: None,
            // Swarm caps (workstream: swarm backend): not configured by the
            // wizard; absent keeps the documented defaults (4/2/4).
            swarm: None,
            // Delegation routes: not configured by the wizard; absent
            // means no routes, so routed delegate calls are refused
            // and direct delegate calls work as before.
            delegation: None,
            goal: None,
            video: None,
            plugins: Default::default(),
            // Only deviations from the all-on default are written, so a
            // default setup keeps the config quiet about a choice it did not
            // make.
            tools: answers
                .tools
                .as_ref()
                .and_then(|t| ToolsSection::from_enabled(t)),
            // Post-edit formatting is opt-in and off by default; the wizard
            // never enables it, so a setup run leaves the section absent.
            formatters: None,
            // Skipped skill dependencies: the durable record `pantheon
            // doctor` reports. Empty = the screen found (or installed)
            // everything, so no section is written.
            skill_deps: if skill_deps_skipped.is_empty() {
                None
            } else {
                Some(crate::config::SkillDepsSection {
                    skipped: skill_deps_skipped,
                })
            },

            // The wizard does not configure gateway channels; absent section
            // keeps the previous default.
            gateway: None,
            // Live voice mode stays off unless the user opts in later.
            voice: None,
            // Only an explicit terminal answer writes the section. Absence
            // never means Direct: a rerun keeps its existing section, while
            // the fresh-setup path below requires a choice before saving.
            terminal: match (
                &answers.terminal_backend,
                &answers.terminal_ssh_host,
                &answers.terminal_ssh_port,
            ) {
                (None, None, None) => None,
                (backend, ssh_host, ssh_port) => {
                    let direct = backend
                        .as_deref()
                        .and_then(pantheon_exec::execution::TerminalBackend::parse)
                        == Some(pantheon_exec::execution::TerminalBackend::Direct);
                    Some(crate::config::TerminalSection {
                        backend: backend.clone(),
                        // Direct is a complete transport choice: do not leave
                        // stale SSH settings behind when replacing SSH.
                        ssh_host: if direct { None } else { ssh_host.clone() },
                        ssh_port: if direct { None } else { *ssh_port },
                    })
                }
            },
        };

        // Merge, don't clobber: the wizard manages a fixed set of sections (model, the
        // tool/provider sections, server, skill_deps). Everything else the
        // operator added by hand - [budget], [nightly], [agents.*],
        // [custom_providers.*], aux model pins, [gateway], [voice], [plugins] -
        // survives a setup re-run, and the wizard names what it kept on stderr.
        //
        // stt/tts use explicit-clear semantics: the Voice screen always resolves them
        // (defaults, answers, or explicit skips), so its value - including None for
        // "group off" - is authoritative and overwrites.
        //
        // A config that exists but doesn't parse aborts setup, so a bad file is never
        // replaced by a fresh default. In particular, CONFIG_LEGACY_SANDBOX keeps
        // its remediation instead of being rewritten as an implicit Direct choice.
        let fresh_install = !Config::path(data_dir).exists();
        let mut cfg = match Config::load(data_dir) {
            Ok(c) => c,
            Err(e) if e.code == "CONFIG_OPEN" => Config::default(),
            Err(e) => {
                if let Some(slot) = wizard_error {
                    *slot = Some(format!("{}: {}", e.cause, e.remediation));
                    return Config::default();
                }
                eprintln!("setup: refusing to run: {}", e.cause);
                eprintln!("setup: fix: {}", e.remediation);
                std::process::exit(1);
            }
        };
        // Validate an answer through the same resolver the runtime uses. This
        // rejects unknown backends, SSH without a host, and invalid ports before
        // any config write; it never supplies a backend for an absent answer.
        if let Some(terminal) = &fresh.terminal {
            if let Err(e) = pantheon_exec::execution::resolve_terminal_section(terminal) {
                if let Some(slot) = wizard_error {
                    *slot = Some(format!("{}: {}", e.cause, e.remediation));
                    return Config::default();
                }
                eprintln!("setup: refusing terminal configuration: {}", e.cause);
                eprintln!("setup: fix: {}", e.remediation);
                std::process::exit(2);
            }
        } else if fresh_install {
            if let Some(slot) = wizard_error {
                *slot = Some(
                    "a fresh setup requires an explicit Direct or SSH terminal choice".to_string(),
                );
                return Config::default();
            }
            eprintln!("setup: a fresh setup requires an explicit Direct or SSH terminal choice");
            eprintln!(
                "setup: fix: choose Local or SSH in the wizard, or pass --terminal-backend direct|ssh (with --ssh-host for SSH)"
            );
            std::process::exit(2);
        }
        // Snapshot for the review screen: what the file holds now, so the
        // review lists real changes rather than restating the answers.
        let before = cfg.clone();
        {
            let mut preserved: Vec<&str> = Vec::new();
            let mut keep = |name: &'static str, set: bool| {
                if set {
                    preserved.push(name);
                }
            };
            keep("[agent]", cfg.agent.is_some());
            keep("[budget]", cfg.budget.is_some());
            keep("[nightly]", cfg.nightly.is_some());
            keep("[repair]", cfg.repair.is_some());
            keep("[temporal]", cfg.temporal.is_some());
            keep("[goal]", cfg.goal.is_some());
            keep("[swarm]", cfg.swarm.is_some());
            keep("[retention]", cfg.retention.is_some());
            keep("[secrets]", cfg.secrets.is_some());
            keep("[tui]", cfg.tui.is_some());
            keep("[gateway]", cfg.gateway.is_some());
            keep("[voice]", cfg.voice.is_some());
            keep("[terminal]", cfg.terminal.is_some());
            keep("[agents.*]", !cfg.agents.is_empty());
            keep("[custom_providers.*]", !cfg.custom_providers.is_empty());
            keep("[plugins]", !cfg.plugins.is_empty());
            // Aux model pins the wizard never touches.
            keep("[judge]", cfg.judge.is_some());
            keep("[embeddings]", cfg.embeddings.is_some());
            keep("[search_synthesis]", cfg.search_synthesis.is_some());
            keep("[vision]", cfg.vision.is_some());
            keep("[video]", cfg.video.is_some());
            keep("[scheduled]", cfg.scheduled.is_some());
            keep("[mcp_synthesis]", cfg.mcp_synthesis.is_some());
            keep("[extraction]", cfg.extraction.is_some());
            keep("[rerank]", cfg.rerank.is_some());
            keep("[planner]", cfg.planner.is_some());
            keep("[verify]", cfg.verify.is_some());
            keep("[compression]", cfg.compression.is_some());
            keep("[title_gen]", cfg.title_gen.is_some());
            keep("[reflect]", cfg.reflect.is_some());
            keep("[consolidation]", cfg.consolidation.is_some());
            if !preserved.is_empty() {
                eprintln!(
                    "setup: kept existing {} (not managed by the wizard)",
                    preserved.join(", ")
                );
            }
        }
        cfg.model = fresh.model;
        cfg.browser = fresh.browser;
        cfg.computer_use = fresh.computer_use;
        cfg.websearch = fresh.websearch;
        // `[mcp]` has no wizard screen: an empty answer means "nothing was
        // collected", never "delete the servers this config declares". A
        // rerun therefore keeps every declared server, and `pantheon mcp
        // remove` stays the one way to drop one.
        if !answers.mcp_servers.is_empty() {
            cfg.mcp = fresh.mcp;
        }
        cfg.stt = fresh.stt;
        cfg.tts = fresh.tts;
        cfg.memory = fresh.memory;
        cfg.server = fresh.server;
        cfg.tools = fresh.tools;
        cfg.skill_deps = fresh.skill_deps;
        // The terminal screen ran only in the wizard: a scripted run
        // leaves the existing section alone, like [mcp] above. An explicit
        // answer replaces it; absence never invents a Direct backend.
        if fresh.terminal.is_some() {
            cfg.terminal = fresh.terminal;
        }
        // The wizard only adds a custom endpoint row; existing rows are preserved.
        if let Some(spec) = &answers.custom_provider {
            insert_custom_row(&mut cfg, spec);
        }

        // Review before writing: the sections this run actually changes, on one
        // screen, with the write as the answer. Nothing is written before it,
        // and a run that changes nothing writes nothing.
        let mut changed: Vec<&str> = Vec::new();
        if before.model != cfg.model {
            changed.push("model");
        }
        if before.tools != cfg.tools {
            changed.push("tools");
        }
        if before.websearch != cfg.websearch {
            changed.push("web search");
        }
        if before.browser != cfg.browser {
            changed.push("browser");
        }
        if before.stt != cfg.stt || before.tts != cfg.tts {
            changed.push("voice");
        }
        if before.memory != cfg.memory {
            changed.push("memory");
        }
        if before.computer_use != cfg.computer_use {
            changed.push("computer use");
        }
        if before.mcp != cfg.mcp {
            changed.push("mcp");
        }
        if before.skill_deps != cfg.skill_deps {
            changed.push("skill deps");
        }
        if before.terminal != cfg.terminal {
            changed.push("terminal");
        }
        if changed.is_empty() {
            return cfg;
        }
        let summary = changed.join(", ");
        if !non_interactive && std::io::stdin().is_terminal() {
            let apply = crate::prompt::pick_confirm(
                "Review",
                &format!("Write these changes: {summary}?"),
                true,
            )
            .unwrap_or(false);
            if !apply {
                // Declined: the file stays exactly as it was.
                return before;
            }
        } else {
            println!("pantheon: changes: {summary}");
        }

        match cfg.save(data_dir) {
            Ok(()) => {
                // Keep the memory-backend selection file in sync when the
                // group is on: it is what the runtime instantiates from.
                // Turning Memory off clears the runtime section, but is not
                // permission to erase a previously selected backend; leave
                // that file untouched so re-enabling Memory can reuse it.
                if group_on(ToolGroup::Memory) {
                    save_backend_selection(
                        data_dir,
                        &pantheon_memory::BackendSelection {
                            name: memory
                                .as_ref()
                                .map(|a| a.id.clone())
                                .unwrap_or_else(|| "native".to_string()),
                            options: memory.as_ref().map(memory_options).unwrap_or_default(),
                        },
                    );
                }
                println!();
                println!("config written: {}", Config::path(data_dir).display());
                // The key lands in <data_dir>/.env, never in config.toml, which
                // holds only the env var name. Surface a write failure loudly:
                // a silent one leaves a config that points at a key nobody has.
                if let Some(key) = raw_key.as_deref() {
                    let env_name = cfg
                        .model
                        .as_ref()
                        .and_then(|m| m.api_key_env.clone())
                        .unwrap_or_default();
                    match crate::dotenv::upsert_dotenv(data_dir, &env_name, key) {
                        Ok(()) => {
                            println!("key written: {}/.env ({env_name})", data_dir.display());
                            // Make the key live in this process too, so a
                            // `setup && doctor` chain in one shell works.
                            std::env::set_var(&env_name, key);
                        }
                        Err(e) => {
                            if let Some(slot) = wizard_error {
                                *slot = Some(format!(
                                    "config was written, but the key could not be saved to {}/.env: {e}; export {env_name} manually, then rerun doctor",
                                    data_dir.display()
                                ));
                                return cfg;
                            }
                            eprintln!(
                                "setup: config written but the key could not be saved to {}/.env: {e}",
                                data_dir.display()
                            );
                            eprintln!("fix: export {env_name}=... manually, then rerun doctor");
                            std::process::exit(1);
                        }
                    }
                } else if let Some(env) = cfg.model.as_ref().and_then(|m| m.api_key_env.clone()) {
                    if std::env::var(&env)
                        .map(|v| !v.trim().is_empty())
                        .unwrap_or(false)
                    {
                        println!("API key: {env} configured");
                    } else {
                        println!("make sure {env} is exported before starting a session");
                    }
                } else if let Some(provider) = cfg.model.as_ref().map(|m| m.provider.as_str()) {
                    if provider == "local" || provider == "lmstudio" {
                        println!("no API key needed for {provider}");
                    } else {
                        // A bare endpoint is not evidence that it is
                        // unauthenticated. A hosted OpenAI-compatible gateway
                        // almost always needs a key, and guessing wrong costs
                        // the user a confusing 401 on first chat.
                        println!(
                            "no API key configured for {provider}; if it needs one, \
                             rerun with --api-key-env <NAME> --key <SECRET>"
                        );
                    }
                } else {
                    println!("no API key configured");
                }
                println!("next: pantheon doctor");
            }
            Err(e) => {
                if let Some(slot) = wizard_error {
                    *slot = Some(e.to_string());
                    return before;
                }
                eprintln!("setup: {e}");
                std::process::exit(1);
            }
        }
        cfg
    }

    /// Validate a pre-set provider answer against the registry. An unknown
    /// id is a hard error: writing it would produce a config the runtime
    /// rejects at startup. The caller decides whether that error is drawn in
    /// the wizard or printed before a scripted exit.
    fn validated_answer(
        what: &str,
        metas: &[ProviderMeta],
        a: ProviderAnswer,
    ) -> Result<ProviderAnswer, String> {
        if setup_providers::find_provider(metas, &a.id).is_some() {
            return Ok(a);
        }
        let ids = metas
            .iter()
            .map(|p| p.id.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        Err(format!(
            "unknown {what} provider {:?}; choose one of: {ids}",
            a.id
        ))
    }

    /// The non-interactive answer for one provider group: the recommended
    /// row (first row when nothing is marked), with kind defaults under
    /// Prompts for the choice; the recommended row is only the default
    /// answer, never an automatic one.
    /// The recommended row completed with its own defaults and no
    /// prompts: ask returns the prefill, confirm declines installs.
    /// `None` only when the registry is empty or a required field has
    /// no default (then the section stays unwritten, doctor reports).
    fn recommended_answer(metas: &[ProviderMeta]) -> Option<ProviderAnswer> {
        let meta = setup_providers::recommended_provider(metas)
            .or_else(|| metas.first())?
            .clone();
        setup_providers::complete_answer(
            &meta,
            &mut |_label, prefill| Some(prefill.to_string()),
            &mut |_question, _def| Some(false),
        )
    }

    fn default_or_prompt(
        what: &str,
        metas: Vec<ProviderMeta>,
        data_dir: &Path,
        hint: Option<&str>,
    ) -> Option<ProviderAnswer> {
        let meta = setup_providers::recommended_provider(&metas)
            .or_else(|| metas.first())?
            .clone();
        println!("{what} provider:");
        if let Some(hint) = hint {
            println!("  ({hint})");
        }
        for p in &metas {
            println!("  {:<12} {}", p.id, p.name);
        }
        loop {
            let choice = prompt_opt(&format!("{what} provider"), Some(&meta.id))?;
            if let Some(m) = setup_providers::find_provider(&metas, &choice) {
                let m = m.clone();
                let answer = setup_providers::complete_answer(
                    &m,
                    &mut |label, prefill| prompt_opt(label, Some(prefill)),
                    &mut |question, def| Some(confirm(question, def)),
                )?;
                // Pick → paste → next group, the same contract the wizard
                // follows: the value is asked once, right after the pick,
                // and only when the var is not already set in this shell.
                if let Some(env) = answer.key_env.as_deref() {
                    collect_answer_key(data_dir, what, env);
                }
                return Some(answer);
            }
            let ids = metas
                .iter()
                .map(|p| p.id.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            println!("unknown provider '{choice}'; choose one of: {ids}");
        }
    }

    /// Text-mode counterpart of the wizard's key collection: pasted value
    /// goes to `<data_dir>/.env` (mode 0600) and is exported in-process so
    /// the rest of this setup run can use it. Empty input leaves the var
    /// unset without re-asking (doctor reports the gap later). Only for
    /// keys whose standard var is not already set - switching providers
    /// therefore never overwrites another provider's existing key.
    fn collect_answer_key(data_dir: &Path, what: &str, env: &str) {
        let already = std::env::var(env)
            .map(|v| !v.trim().is_empty())
            .unwrap_or(false);
        if already {
            return;
        }
        let value = prompt(
            &format!("{what}: paste the key for {env} (saved to .env; empty = skip)"),
            Some(""),
        );
        let value = value.trim();
        if value.is_empty() {
            return;
        }
        match crate::dotenv::upsert_dotenv(data_dir, env, value) {
            Ok(()) => {
                std::env::set_var(env, value);
                println!("key written: {}/.env ({env})", data_dir.display());
            }
            Err(e) => {
                eprintln!("setup: could not save the key to .env: {e}");
                eprintln!("setup: export {env}=... yourself before starting a session");
            }
        }
    }

    /// Resolve one provider-backed group: a disabled tool group resolves
    /// to nothing (the section is not written); a pre-set answer is
    /// validated; otherwise the user picks interactively.
    fn resolve_provider(
        non_interactive: bool,
        what: &str,
        metas: Vec<ProviderMeta>,
        pre: Option<ProviderAnswer>,
        group_on: bool,
        data_dir: &Path,
        hint: Option<&str>,
    ) -> Result<Option<ProviderAnswer>, String> {
        if !group_on {
            return Ok(None);
        }
        let resolved = match pre {
            Some(a) => Some(validated_answer(what, &metas, a)?),
            // Wizard Esc/cancel and scripted runs: recommended row,
            // no stdin re-ask.
            None if non_interactive => recommended_answer(&metas),
            None => default_or_prompt(what, metas, data_dir, hint),
        };
        // A local backend whose binary is missing and install was
        // skipped/failed must not be written as if it works
        // (complaints 54/55): no section, doctor stays honest.
        Ok(resolved.filter(|a| !a.skipped))
    }

    /// `[browser]`: the key env and URL route to backend-specific fields;
    /// the ids come from the registry's `BackendKind::id()`.
    fn browser_section(a: &ProviderAnswer) -> BrowserSection {
        let mut s = BrowserSection {
            backend: Some(a.id.clone()),
            ..Default::default()
        };
        match a.id.as_str() {
            "steel" => {
                s.steel_api_key_secret = a.key_env.clone();
            }
            // Setup-only row id: same backend, instance URL instead of a
            // cloud key. The config stores the real backend id so the
            // runtime never sees the picker fiction.
            "steel_selfhosted" => {
                s.backend = Some("steel".to_string());
                s.steel_base_url = a.url.clone();
            }
            "browserbase" => {
                s.browserbase_api_key_secret = a.key_env.clone();
            }
            _ => {}
        }
        for (k, v) in &a.options {
            match k.as_str() {
                "steel_base_url" => s.steel_base_url = Some(v.clone()),
                "browserbase_project_id" => s.browserbase_project_id = Some(v.clone()),
                _ => {}
            }
        }
        s
    }

    /// `[stt]` / `[tts]`: the backend id plus its options. The key env is
    /// written only when the user named a different one than the catalog
    /// default - the default stays implicit.
    fn voice_section(a: &ProviderAnswer) -> VoiceSection {
        let mut options: HashMap<String, String> = a.options.iter().cloned().collect();
        if let Some(env) = &a.key_env {
            let is_default = pantheon_providers::voice_key_env(&a.id) == Some(env.as_str());
            if !is_default {
                options.insert("api_key_env".to_string(), env.clone());
            }
        }
        VoiceSection {
            backend: a.id.clone(),
            options,
        }
    }

    /// `[mcp]`: one `[mcp.servers.<name>]` table per server from the
    /// wizard's Extensions screen - the single seam every MCP producer
    /// funnels through (the Extensions screen today, the bundled catalog
    /// tomorrow). Empty = the screen never ran, nothing was added, or
    /// extensions were skipped: no section is written and the master
    /// switch keeps its default (on, with zero servers).
    fn mcp_section(servers: &[(String, McpServerEntry)]) -> Option<McpSection> {
        if servers.is_empty() {
            return None;
        }
        Some(McpSection {
            enabled: None,
            servers: servers.iter().cloned().collect(),
        })
    }

    /// `[memory]`: native is the runtime default, so it writes nothing.
    /// Anything else records the backend plus its URL option. The HTTP
    /// bridge's environment instruction is emitted here exactly once; the
    /// save path reuses the pure option mapper below.
    fn memory_section(answer: &Option<ProviderAnswer>) -> Option<MemorySection> {
        let a = answer.as_ref()?;
        if a.id == "native" {
            return None;
        }
        if let Some(notice) = memory_notice(a) {
            crate::prompt::setup_log(notice);
        }
        Some(MemorySection {
            backend: a.id.clone(),
            options: memory_options(a),
        })
    }

    /// The HTTP bridge reads its URL from the environment, not `options.url`.
    /// Keep this notice separate from the pure option mapping so building the
    /// config and saving its selection cannot print the same instruction twice.
    fn memory_notice(a: &ProviderAnswer) -> Option<String> {
        if a.id != "http" {
            return None;
        }
        a.url.as_ref().map(|url| {
            format!(
                "pantheon: the http memory backend reads its URL from the environment - export PANTHEON_MEMORY_HTTP_URL={url} in your shell"
            )
        })
    }

    /// The option map for a non-native memory backend. HTTP deliberately has
    /// no `options.url`; its notice above tells the operator the real env var.
    fn memory_options(a: &ProviderAnswer) -> HashMap<String, String> {
        let mut options = HashMap::new();
        if let Some(url) = &a.url {
            if a.id != "http" {
                options.insert("url".to_string(), url.clone());
            }
        }
        options
    }

    /// True when a provider string is a bare endpoint rather than a catalog id.
    fn looks_like_url(provider: &str) -> bool {
        provider.starts_with("http://") || provider.starts_with("https://")
    }

    fn backend_selection_path(data_dir: &Path) -> std::path::PathBuf {
        data_dir.join("memory-backend.toml")
    }

    fn load_backend_selection(data_dir: &Path) -> pantheon_memory::BackendSelection {
        std::fs::read_to_string(backend_selection_path(data_dir))
            .ok()
            .and_then(|s| toml::from_str(&s).ok())
            .unwrap_or_default()
    }

    fn save_backend_selection(data_dir: &Path, sel: &pantheon_memory::BackendSelection) {
        if let Ok(text) = toml::to_string_pretty(sel) {
            let _ = std::fs::write(backend_selection_path(data_dir), text);
        }
    }

    /// `pantheon setup --help`.
    fn setup_help() {
        eprintln!("usage: pantheon setup [options]");
        eprintln!(
            "  --provider ID          default model provider (catalog id, URL, or \"local\")"
        );
        eprintln!("  --model MODEL          default model name");
        eprintln!("  --api-key-env NAME     env var holding the provider API key");
        eprintln!(
            "  --key SECRET           raw API key (goes to <data_dir>/.env, never config.toml)"
        );
        eprintln!("  --fallback-provider ID fallback provider");
        eprintln!("  --fallback-model MODEL fallback model");
        eprintln!("  --websearch-provider ID [--websearch-key-env NAME] [--websearch-url URL]");
        eprintln!("  --browser-provider ID   [--browser-key-env NAME]   [--browser-url URL]");
        eprintln!("  --stt-provider ID       [--stt-key-env NAME]       [--stt-url URL]");
        eprintln!("  --tts-provider ID       [--tts-key-env NAME]       [--tts-url URL]");
        eprintln!("  --memory ID            memory backend");
        eprintln!("  --computer ID          computer-use driver");
        eprintln!("  --terminal-backend ID  explicit terminal backend: direct (or local) or ssh");
        eprintln!("  --ssh-host HOST        SSH host (user@host), required for ssh");
        eprintln!("  --ssh-port PORT        SSH port (optional; the client default is 22)");
        eprintln!();
        eprintln!("--provider + --model + --terminal-backend run fully non-interactively");
        eprintln!("(recommended backends, no prompts). Fresh scripted setup requires an");
        eprintln!("explicit terminal choice. Without them the wizard prompts");
        eprintln!("interactively. Re-running setup merges: the wizard rewrites the");
        eprintln!("sections it manages and keeps everything else ([budget],");
        eprintln!("[nightly], [agents.*], [custom_providers.*], aux pins, ...).");
    }

    /// `pantheon setup`: flag parsing over the wizard.
    pub fn cmd_setup(args: &[String]) {
        let raw: &[String] = &args[1.min(args.len())..];
        // `--help` prints help and exits 0 instead of entering the wizard; help is not
        // a setup run.
        if raw.iter().any(|a| a == "--help" || a == "-h") {
            setup_help();
            std::process::exit(0);
        }
        // Unknown flags and stray positionals are errors, not a silent wizard run as if
        // nothing was asked for.
        {
            let known = [
                "provider",
                "model",
                "api-key-env",
                "fallback-provider",
                "fallback-model",
                "websearch-provider",
                "websearch-key-env",
                "websearch-url",
                "browser-provider",
                "browser-key-env",
                "browser-url",
                "stt-provider",
                "stt-key-env",
                "stt-url",
                "tts-provider",
                "tts-key-env",
                "tts-url",
                "memory",
                "computer",
                "terminal-backend",
                "ssh-host",
                "ssh-port",
                "key",
                "help",
                "h",
            ];
            // Every flag here takes a value, in `--flag VALUE` or
            // `--flag=VALUE` form (Args::parse reads both), so a value token
            // must be skipped, not mistaken for a stray positional. Mirroring
            // Args::parse, a value flag followed by another `--` flag is a
            // boolean switch, so the following flag is not eaten as its value.
            let value_flags = [
                "provider",
                "model",
                "api-key-env",
                "fallback-provider",
                "fallback-model",
                "websearch-provider",
                "websearch-key-env",
                "websearch-url",
                "browser-provider",
                "browser-key-env",
                "browser-url",
                "stt-provider",
                "stt-key-env",
                "stt-url",
                "tts-provider",
                "tts-key-env",
                "tts-url",
                "memory",
                "computer",
                "terminal-backend",
                "ssh-host",
                "ssh-port",
                "key",
            ];
            let toks: &[String] = raw.get(1..).unwrap_or(&[]);
            let mut i = 0;
            while i < toks.len() {
                let tok = &toks[i];
                if let Some(stripped) = tok.strip_prefix("--") {
                    let name = stripped.split('=').next().unwrap_or(stripped);
                    if !known.contains(&name) {
                        eprintln!("setup: unknown flag '--{name}' (see `pantheon setup --help`)");
                        std::process::exit(2);
                    }
                    if value_flags.contains(&name) && !tok.contains('=') {
                        if let Some(v) = toks.get(i + 1) {
                            if !v.starts_with("--") {
                                i += 1;
                            }
                        }
                    }
                } else if tok.starts_with('-') {
                    eprintln!("setup: unknown flag '{tok}' (see `pantheon setup --help`)");
                    std::process::exit(2);
                } else {
                    eprintln!("setup: unexpected argument '{tok}' (this command takes flags only)");
                    std::process::exit(2);
                }
                i += 1;
            }
        }
        let parsed = crate::args::Args::parse(raw);
        // A terminal with no flags is the interactive case, and the TUI
        // wizard is the experience that was built for it: lists, pickers,
        // and a visible flow instead of a stdin prompt loop. The text path
        // stays for scripted setup with explicit flags and for pipes, where
        // a full-screen wizard cannot render at all. Without this, the
        // installer's "run `pantheon setup`" advice handed the user the
        // weaker of the two paths.
        if std::io::stdin().is_terminal()
            && std::io::stdout().is_terminal()
            && parsed.flag("provider").is_none()
            && parsed.flag("model").is_none()
            && parsed.flag("terminal-backend").is_none()
            && parsed.flag("ssh-host").is_none()
            && parsed.flag("ssh-port").is_none()
        {
            let dir = crate::terminal::data_dir();
            crate::setup_wizard::run_setup_flow(&dir);
            // The wizard wrote the config; asking for `pantheon` again is a
            // second command for the same intent. Enter opens the session,
            // Esc leaves the operator at their shell.
            if crate::entry::is_configured(&dir)
                && crate::prompt::pick_confirm(
                    "Setup",
                    "Open your session now? Enter opens it, Esc goes back to the shell",
                    true,
                )
                .unwrap_or(false)
            {
                crate::entry::launch_after_setup(dir);
            }
            std::process::exit(0);
        }
        let flag = |name: &str| parsed.flag(name);
        // Provider answers from flags: ids are validated against the
        // registries in run_setup; key env / URL ride along where given.
        let websearch = flag("websearch-provider").map(|id| ProviderAnswer {
            id,
            key_env: flag("websearch-key-env"),
            url: flag("websearch-url"),
            ..Default::default()
        });
        let browser = flag("browser-provider").map(|id| ProviderAnswer {
            id,
            key_env: flag("browser-key-env"),
            url: flag("browser-url"),
            ..Default::default()
        });
        let stt = flag("stt-provider").map(|id| ProviderAnswer {
            id,
            key_env: flag("stt-key-env"),
            url: flag("stt-url"),
            ..Default::default()
        });
        let tts = flag("tts-provider").map(|id| ProviderAnswer {
            id,
            key_env: flag("tts-key-env"),
            url: flag("tts-url"),
            ..Default::default()
        });
        let terminal_ssh_port = flag("ssh-port").map(|value| {
            value.parse::<u16>().unwrap_or_else(|_| {
                eprintln!("setup: --ssh-port must be a number between 1 and 65535");
                std::process::exit(2);
            })
        });
        let answers = SetupAnswers {
            provider: flag("provider"),
            model: flag("model"),
            api_key_env: flag("api-key-env"),
            key_written: false,
            fallback_provider: flag("fallback-provider"),
            fallback_model: flag("fallback-model"),
            tools: None,
            websearch,
            browser,
            stt,
            tts,
            memory: flag("memory").map(|id| ProviderAnswer {
                id,
                ..Default::default()
            }),
            computer: flag("computer").map(|id| ProviderAnswer {
                id,
                ..Default::default()
            }),
            key: flag("key"),
            custom_provider: None,
            terminal_backend: flag("terminal-backend"),
            terminal_ssh_host: flag("ssh-host"),
            terminal_ssh_port,
            // The flags path never skips: skip is a wizard-screen decision.
            skipped_tools: Vec::new(),
            skipped_stt: false,
            skipped_tts: false,
            skill_deps_skipped: Vec::new(),
            mcp_servers: Vec::new(),
            from_wizard: false,
        };
        // --provider + --model select the scripted no-stdin provider flow;
        // fresh setup also requires --terminal-backend. Anything less is
        // asked for interactively or refused - Pantheon does not choose a
        // provider, model, or terminal transport for the user.
        run_setup(&crate::terminal::data_dir(), answers);
    }
}

pub mod setup_wizard {
    //! Setup, as a sequence of TUI screens.
    //!
    //! The wizard is an orchestrator over the shared component layer, not a
    //! second implementation of it. Every screen here is a `Select`, a
    //! `MultiSelect`, a `TextInput`, or a `Confirm` from `pantheon-tui`, drawn by
    //! the same event loop that draws a session. The branch is resolved from the
    //! answers, so the branch is resolved from what the operator chose rather
    //! than a fixed step count that a skipped screen would make a lie. The
    //! part name comes from one table shared by every screen.
    //!
    //! Three choices on a fresh install. "Recommended setup" runs Provider →
    //! Key → Model → explicit Direct/SSH Terminal → one drawn Review with the
    //! approved minimal local tool set. "Full walk" continues through Tools,
    //! gated provider screens, optional Gateway tokens, and a service-install
    //! choice that is acted on only after Review. "Set up later" writes the
    //! minimal config and opens the app with nothing configured.
    //!
    //! Auxiliary model pins are not asked here: they are managed
    //! anytime with `pantheon model`.
    //!
    //! The model screen merges the catalog's curated entries with the
    //! provider's live `/models` list for OpenAI-compatible providers,
    //! keyless-first with a graceful curated fallback; each row tags its
    //! context window and per-million-token price when known.
    //!
    //! Nothing here writes config directly. Answers are collected, then handed to
    //! `setup::run_setup`, which is the same code path `pantheon setup`
    //! uses and the eval suite covers. A screen that appears without a runtime
    //! consumer behind it is a lie the user finds out about later, so the only
    //! screens offered are ones that write something the runtime reads.

    // Setup status belongs on a drawn screen, not in the alternate-screen
    // void. These module-local macros route the existing print call sites
    // through the collector; outside an active TUI setup they print normally.
    macro_rules! println {
        ($($arg:tt)*) => {
            crate::prompt::setup_log(format!($($arg)*))
        };
    }
    macro_rules! eprintln {
        ($($arg:tt)*) => {
            crate::prompt::setup_error(format!($($arg)*))
        };
    }

    use std::collections::HashMap;
    use std::path::Path;

    use crate::notify::is_executable_file;
    use crate::setup_graph::{sections, Answers, Mode, Section};
    use crate::widget::{Chrome, Item};

    use crate::config::{Config, ModelSection};
    use crate::setup::{CustomProviderSpec, SetupAnswers};
    use crate::setup_providers;
    use pantheon_api::config::{McpServerEntry, ToolGroup, ToolsSection};

    /// One screen of the wizard's linear spine. Esc moves to the
    /// previous screen; Esc on Provider returns to the entry screen.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum SetupStep {
        Provider,
        Key,
        Model,
        Terminal,
    }

    /// Where Esc from `step` goes. `None` means the entry screen; the
    /// entry screen's own Esc cancels without writing config.
    fn esc_step(step: SetupStep) -> Option<SetupStep> {
        match step {
            SetupStep::Provider => None,
            SetupStep::Key => Some(SetupStep::Provider),
            SetupStep::Model => Some(SetupStep::Key),
            SetupStep::Terminal => Some(SetupStep::Model),
        }
    }

    /// `/model`'s fallback when no provider has a key on file: run the
    /// provider and key screens in place, so the fix happens inside the
    /// running session instead of sending the operator to another command.
    ///
    /// Returns true only when a key was actually saved: an Esc, a keyless
    /// provider or a skipped paste leaves the caller's message standing.
    pub fn pick_provider_key(data_dir: &Path) -> bool {
        let Some((provider, _custom, _note)) = pick_provider() else {
            return false;
        };
        let env = match pick_model_key_env(data_dir, &provider, None) {
            Some(Some(env)) => env,
            // Keyless provider, or Esc on the key screen: no key on file.
            Some(None) | None => return false,
        };
        std::env::var(&env)
            .map(|v| !v.trim().is_empty())
            .unwrap_or(false)
    }

    /// What an existing install's setup run should do. The first entry changes
    /// nothing, because a command that is safe to rerun must be safe when
    /// nothing needs changing.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Entry {
        /// Change nothing.
        Keep,
        /// Provider, key and model only.
        Model,
        /// Tools and MCP servers only; the model stays as it is.
        Tools,
        /// Walk every screen again.
        Everything,
        /// Provision from scratch: Blank Slate inside the wizard.
        StartOver,
    }

    /// The current settings, as the answers row of the first screen. `None`
    /// when there is nothing to review: no config, no model, or a file that
    /// does not parse (the entry point reports that one instead).
    fn current_summary(data_dir: &Path) -> Option<Vec<(String, String)>> {
        let cfg = Config::load(data_dir).ok()?;
        let model = cfg.model.as_ref()?;
        if model.model.trim().is_empty() {
            return None;
        }
        let key = model
            .api_key_env
            .clone()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| "none".to_string());
        let mcp = cfg.mcp.as_ref().map(|m| m.servers.len()).unwrap_or(0);
        let off = cfg
            .tools
            .as_ref()
            .map(|t| {
                ToolGroup::all()
                    .iter()
                    .filter(|g| !t.is_enabled(**g))
                    .count()
            })
            .unwrap_or(0);
        Some(vec![
            ("provider".to_string(), model.provider.clone()),
            ("model".to_string(), model.model.clone()),
            ("key".to_string(), key),
            ("tools off".to_string(), off.to_string()),
            ("mcp".to_string(), mcp.to_string()),
        ])
    }

    /// The first screen on a configured install: the current settings in the
    /// header, then five choices. Esc keeps everything.
    fn pick_entry(summary: &[(String, String)]) -> Option<Entry> {
        let mut chrome = Chrome::part("Setup");
        for (label, value) in summary {
            chrome = chrome.answer(label.clone(), value.clone());
        }
        let items = vec![
            Item::new("Keep everything", "keep").desc("change nothing; Enter opens the session"),
            Item::new("Change the model", "model").desc("provider, key and model only"),
            Item::new("Change tools and integrations", "tools")
                .desc("tool groups and MCP servers only"),
            Item::new("Reconfigure everything", "all")
                .desc("walk every screen again; only what you answer is written"),
            Item::new("Start over", "reset").desc("clear the agent setup and provision again"),
        ];
        let chrome = chrome.question("What do you want to change?").status(
            "safe to rerun: nothing changes unless you pick it, and your data is never touched",
        );
        crate::prompt::pick_with(chrome, items).map(|v| match v.as_str() {
            "model" => Entry::Model,
            "tools" => Entry::Tools,
            "all" => Entry::Everything,
            "reset" => Entry::StartOver,
            _ => Entry::Keep,
        })
    }

    /// "Change the model": the provider, key and model screens, then a write
    /// that touches `[model]` (and a typed custom endpoint) and nothing else.
    fn run_model_only(data_dir: &Path) {
        crate::prompt::set_setup_branch(
            vec![Section::Provider, Section::Key, Section::Model],
            false,
        );
        crate::prompt::set_setup_section(Section::Provider);
        let Some((provider, custom, note)) = pick_provider() else {
            return;
        };
        crate::prompt::set_setup_section(Section::Key);
        let key_env = match pick_model_key_env(data_dir, &provider, custom.as_ref()) {
            Some(Some(env)) => env,
            // Keyless provider, or Esc on the key screen: no model change.
            Some(None) | None => return,
        };
        crate::prompt::set_setup_section(Section::Model);
        let Some(model) = pick_model(&provider, custom.as_ref(), Some(key_env.as_str()), &note)
        else {
            return;
        };
        write_model(data_dir, &provider, &model, Some(key_env), custom);
    }

    /// Write only `[model]` (plus a typed custom endpoint row). Everything the
    /// section already carried - the fallback chain, the reasoning effort, the
    /// depth directive, the timeout - is kept: this path asked for a provider
    /// and a model, not for those to be reset.
    fn write_model(
        data_dir: &Path,
        provider: &str,
        model: &str,
        key_env: Option<String>,
        custom: Option<CustomProviderSpec>,
    ) {
        // A file that exists but does not parse is never overwritten with a
        // fresh default: the same rule the full setup path applies. Abort
        // before touching anything on disk.
        let mut cfg = match Config::load(data_dir) {
            Ok(cfg) => cfg,
            Err(e) if e.code == "CONFIG_OPEN" => Config::default(),
            Err(e) => {
                eprintln!("pantheon: could not change the model: {}", e.cause);
                eprintln!("pantheon: fix: {}", e.remediation);
                return;
            }
        };
        let old = cfg.model.clone();
        cfg.model = Some(ModelSection {
            provider: provider.to_string(),
            model: model.to_string(),
            api_key_env: key_env,
            fallbacks: old
                .as_ref()
                .map(|m| m.fallbacks.clone())
                .unwrap_or_default(),
            reasoning: old.as_ref().and_then(|m| m.reasoning.clone()),
            reasoning_budget: old.as_ref().and_then(|m| m.reasoning_budget),
            depth_directives: old.as_ref().and_then(|m| m.depth_directives),
            timeout_ms: old.as_ref().and_then(|m| m.timeout_ms),
        });
        if let Some(spec) = &custom {
            let models = cfg
                .custom_providers
                .get(&spec.name)
                .map(|s| s.models.clone())
                .unwrap_or_default();
            cfg.custom_providers.insert(
                spec.name.clone(),
                crate::config::CustomProviderSection {
                    label: None,
                    base_url: spec.base_url.clone(),
                    api_mode: spec.api_mode.clone(),
                    key_env: spec.key_env.clone(),
                    models,
                },
            );
        }
        match cfg.save(data_dir) {
            Ok(()) => {
                println!("pantheon: wrote {}", data_dir.join("config.toml").display());
                println!("pantheon: model is {provider}/{model}");
            }
            Err(e) => eprintln!("pantheon: could not write the config: {e}"),
        }
    }

    /// Provision the runtime with no agent from the configured install's
    /// "Start over" entry. Sections the wizard does not own are kept by
    /// `run_setup`'s merge; tool groups are explicitly all-off.
    fn commit_blank(data_dir: &Path) {
        commit(
            data_dir,
            SetupAnswers {
                provider: None,
                model: None,
                api_key_env: None,
                key_written: false,
                fallback_provider: None,
                fallback_model: None,
                // Blank Slate is explicitly all-off; absent `[tools]` would
                // mean all-on at runtime.
                tools: Some(Vec::new()),
                websearch: None,
                browser: None,
                stt: None,
                tts: None,
                memory: None,
                computer: None,
                key: None,
                custom_provider: None,
                terminal_backend: None,
                terminal_ssh_host: None,
                terminal_ssh_port: None,
                skipped_tools: Vec::new(),
                skipped_stt: false,
                skipped_tts: false,
                // Blank provisions no agent and no skills, so the
                // skill-deps screen never runs here.
                skill_deps_skipped: Vec::new(),
                mcp_servers: Vec::new(),
                from_wizard: false,
            },
            Mode::Blank,
            ServiceCommit::None,
        );
    }

    /// "Set up later": write the minimal config a session needs to open.
    ///
    /// No model and no provider, and every tool group written off, so the
    /// capability policy is ask-by-default and nothing runs unasked. Every
    /// feature that needs configuration then says so on its own surface,
    /// instead of failing in a way that reads as a broken agent. A fresh
    /// deferred install also leaves `[terminal]` unconfigured: deferral is
    /// not consent to Direct, and a later full setup asks explicitly.
    ///
    /// A config that exists but does not parse or cannot be read is refused,
    /// never replaced: the operator's evidence of what went wrong has to survive.
    pub fn setup_later(data_dir: &Path) {
        let mut cfg = match Config::load(data_dir) {
            Ok(cfg) => cfg,
            Err(e) if e.code == "CONFIG_OPEN" => Config::default(),
            Err(e) => {
                eprintln!("pantheon: refusing to overwrite the config: {}", e.cause);
                eprintln!("pantheon: fix: {}", e.remediation);
                return;
            }
        };
        // A deferred setup has no agent, so it keeps no model pin: "later"
        // must not leave a half-resolved provider and model behind.
        cfg.model = None;
        // Every group off, written explicitly: an absent `[tools]` means every
        // group on, which is the opposite of "nothing is configured yet".
        cfg.tools = ToolsSection::from_enabled(&[]);
        match cfg.save(data_dir) {
            // The session header is the confirmation: no model is configured.
            // Avoid an extra status screen for a user who chose "later".
            Ok(()) => {}
            Err(e) => eprintln!("pantheon: could not write the config: {e}"),
        }
    }

    /// "Change tools and integrations": the Tools checklist and the Extensions
    /// screen, then a write of only those two sections. Provider, model and
    /// every section with no screen are carried through unchanged.
    fn run_tools_only(data_dir: &Path) {
        crate::prompt::set_setup_branch(vec![Section::Tools, Section::Extensions], false);
        let mut cfg = match Config::load(data_dir) {
            Ok(cfg) => cfg,
            Err(e) => {
                eprintln!("pantheon: could not change tools: {}", e.cause);
                eprintln!("pantheon: fix: {}", e.remediation);
                return;
            }
        };
        crate::prompt::set_setup_section(Section::Tools);
        let tools = pick_tools(data_dir);
        crate::prompt::set_setup_section(Section::Extensions);
        let mcp_servers = pick_extensions(data_dir).unwrap_or_default();
        // The shared setup path resolves every `None` answer to a recommended
        // default, so a tools-only run cannot go through it without seeding
        // answers the user never gave. Write the two sections this path owns
        // directly and leave the rest of the document untouched.
        cfg.tools = ToolsSection::from_enabled(&tools);
        if !mcp_servers.is_empty() {
            let mut section = cfg.mcp.take().unwrap_or_default();
            for (name, entry) in mcp_servers {
                section.servers.insert(name, entry);
            }
            cfg.mcp = Some(section);
        }
        match cfg.save(data_dir) {
            Ok(()) => println!(
                "pantheon: wrote tools and integrations to {}",
                Config::path(data_dir).display()
            ),
            Err(e) => eprintln!("pantheon: could not write the config: {e}"),
        }
    }

    /// Run the wizard to completion, then write the result. Entry Esc cancels;
    /// Provider Esc returns to entry; later spine screens step back one.
    pub fn run_setup_flow(data_dir: &Path) {
        crate::prompt::begin_setup_steps();
        run_setup_flow_inner(data_dir);
        crate::prompt::finish_setup_steps();
        crate::prompt::end_setup_steps();
    }

    fn run_setup_flow_inner(data_dir: &Path) {
        crate::prompt::set_setup_section(Section::Entry);
        // An existing install keeps its configuration-manager entry. Full
        // reconfiguration goes straight to the Full spine; the other rows
        // retain their existing narrow write paths.
        if let Some(summary) = current_summary(data_dir) {
            match pick_entry(&summary) {
                Some(Entry::Model) => {
                    run_model_only(data_dir);
                    return;
                }
                Some(Entry::Tools) => {
                    run_tools_only(data_dir);
                    return;
                }
                Some(Entry::StartOver) => {
                    commit_blank(data_dir);
                    return;
                }
                Some(Entry::Everything) => {
                    run_spine(data_dir, Mode::Full);
                    return;
                }
                // Keep, or Esc at the menu: nothing is written.
                _ => return,
            }
        }

        loop {
            crate::prompt::set_setup_section(Section::Entry);
            match pick_setup_mode() {
                Some(Mode::Blank) => {
                    setup_later(data_dir);
                    return;
                }
                Some(mode) => match run_spine(data_dir, mode) {
                    SpineExit::Entry => continue,
                    SpineExit::Done => return,
                },
                None => return,
            }
        }
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum SpineExit {
        Entry,
        Done,
    }

    /// Provider → Key → Model → explicit Terminal, then the selected branch.
    /// The model fetch runs after Key so it can use the key just entered.
    fn run_spine(data_dir: &Path, mode: Mode) -> SpineExit {
        let answers = Answers {
            mode: Some(mode),
            ..Default::default()
        };
        crate::prompt::set_setup_branch(sections(&answers), mode == Mode::Recommended);
        let mut step = SetupStep::Provider;
        let mut provider = String::new();
        let mut custom: Option<CustomProviderSpec> = None;
        let mut model_choice: Option<String> = None;
        let mut api_key_env_choice: Option<String> = None;
        let mut key_written = false;
        let mut provider_note = String::new();
        loop {
            match step {
                SetupStep::Provider => {
                    crate::prompt::set_setup_section(Section::Provider);
                    match pick_provider_for_mode(mode) {
                        Some((p, c, note)) => {
                            provider = p;
                            custom = c;
                            provider_note = note;
                            step = SetupStep::Key;
                        }
                        None => match esc_step(step) {
                            Some(prev) => step = prev,
                            None => return SpineExit::Entry,
                        },
                    }
                }
                SetupStep::Key => {
                    crate::prompt::set_setup_section(Section::Key);
                    match pick_model_key_env_tracked(data_dir, provider.as_str(), custom.as_ref()) {
                        Some((env, written)) => {
                            api_key_env_choice = env;
                            key_written |= written;
                            step = SetupStep::Model;
                        }
                        None => match esc_step(step) {
                            Some(prev) => step = prev,
                            None => return SpineExit::Entry,
                        },
                    }
                }
                SetupStep::Model => {
                    crate::prompt::set_setup_section(Section::Model);
                    match pick_model(
                        provider.as_str(),
                        custom.as_ref(),
                        api_key_env_choice.as_deref(),
                        &provider_note,
                    ) {
                        Some(model) => {
                            model_choice = Some(model);
                            step = SetupStep::Terminal;
                        }
                        None => match esc_step(step) {
                            Some(prev) => step = prev,
                            None => return SpineExit::Entry,
                        },
                    }
                }
                SetupStep::Terminal => {
                    crate::prompt::set_setup_section(Section::Terminal);
                    match pick_terminal(data_dir) {
                        Some(terminal) => {
                            match mode {
                                Mode::Recommended => run_recommended(
                                    data_dir,
                                    provider,
                                    model_choice,
                                    custom,
                                    api_key_env_choice,
                                    key_written,
                                    terminal,
                                ),
                                Mode::Full => run_full(
                                    data_dir,
                                    provider,
                                    model_choice,
                                    custom,
                                    api_key_env_choice,
                                    key_written,
                                    terminal,
                                ),
                                Mode::Blank => unreachable!("blank exits at entry"),
                            }
                            return SpineExit::Done;
                        }
                        None => match esc_step(step) {
                            Some(prev) => step = prev,
                            None => return SpineExit::Entry,
                        },
                    }
                }
            }
        }
    }

    /// Collect a key's value when its env var is not already set, save it
    /// to `<data_dir>/.env` (mode 0600), and export it in-process so the
    /// model fetch right after can use it. A declined or empty paste leaves
    /// the var unset on purpose; the model screen then names the var so the
    /// fix is obvious. Shared by the catalog and custom-endpoint paths.
    /// What the key screen did with the paste.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum KeyEntry {
        /// A key was written to .env and exported in-process.
        Saved,
        /// Empty submit or an already-set var: no new key was written.
        Skipped,
        /// Esc. The caller decides what that means: back (model key) or
        /// skip-forward (tool-group keys, whose pick flow treats Esc as
        /// cancel-to-default by design).
        Back,
    }

    fn ensure_key_value(data_dir: &Path, name: &str, label: &str, esc_hint: &str) -> KeyEntry {
        let already_set = std::env::var(name)
            .map(|v| !v.trim().is_empty())
            .unwrap_or(false);
        if already_set {
            return KeyEntry::Skipped;
        }
        let mut error: Option<String> = None;
        loop {
            let status = error
                .clone()
                .unwrap_or_else(|| "saved to .env (owner-only), never to config.toml".to_string());
            let chrome = Chrome::part("Agent")
                .question(format!("{label} API key"))
                .answer("part", "key")
                .answer("env", name)
                .status(status);
            let Some(value) = crate::prompt::secret_with(chrome, "paste the key", esc_hint) else {
                return KeyEntry::Back;
            };
            let value = value.trim();
            if value.is_empty() {
                return KeyEntry::Skipped;
            }
            match crate::dotenv::upsert_dotenv(data_dir, name, value) {
                Ok(()) => {
                    std::env::set_var(name, value);
                    return KeyEntry::Saved;
                }
                Err(e) => {
                    error = Some(format!(
                        "could not save the key to .env: {e}; export {name} manually before the fetch, or try again"
                    ));
                }
            }
        }
    }

    /// Collect a tool provider's key value when its env var is not already
    /// set: masked paste → `<data_dir>/.env` → in-process export, the same
    /// path model keys take. Empty/skipped leaves it unset; the runtime
    /// skips keyless providers cleanly and `doctor` reports the gap.
    /// Keyless/local answers carry no `key_env` and pass through untouched.
    fn ensure_answer_key(data_dir: &Path, answer: &setup_providers::ProviderAnswer, label: &str) {
        if let Some(env) = answer.key_env.as_deref() {
            // Tool-group keys keep their flow's Esc semantics (cancel-to-
            // default), so Esc here skips the key and the flow moves on.
            // The hint says that instead of promising a back that never comes.
            let _ = ensure_key_value(data_dir, env, label, "esc keeps the default");
        }
    }

    /// Pick → key collection in one step: after a provider choice lands,
    /// a `Chosen` answer with a key gets its value prompt immediately, so
    /// the flow is pick → paste → next group. Skipped/cancelled picks pass
    /// through untouched.
    fn collect_pick_key(data_dir: &Path, pick: &setup_providers::ProviderPick, label: &str) {
        if let setup_providers::ProviderPick::Chosen(a) = pick {
            ensure_answer_key(data_dir, a, label);
        }
    }

    /// Configure the model provider's API key: the env var name the config
    /// stores under `[model].api_key_env`, plus the value when the var is
    /// not already set. Returns `Some(env)` to proceed (env may be None for
    /// keyless providers) or `None` when Esc on the key screen sends the
    /// flow back to the provider step.
    ///
    /// Naming a var the user never exported is the trap that made the model
    /// fetch come back empty (groq's `/models` is 401 without a key, so the
    /// list fell back to the single catalog model). So when the named var
    /// is not set in this shell, the wizard offers to take the value now,
    /// writes it to `<data_dir>/.env` (mode 0600, via the same path the
    /// text setup uses), and exports it in-process so the model fetch below
    /// can actually use it. A declined paste still records the name; the
    /// model screen then says plainly that the var is unset.
    fn pick_model_key_env(
        data_dir: &Path,
        provider: &str,
        custom: Option<&CustomProviderSpec>,
    ) -> Option<Option<String>> {
        pick_model_key_env_tracked(data_dir, provider, custom).map(|(env, _)| env)
    }

    /// The env answer plus whether this run actually wrote `.env`.
    fn pick_model_key_env_tracked(
        data_dir: &Path,
        provider: &str,
        custom: Option<&CustomProviderSpec>,
    ) -> Option<(Option<String>, bool)> {
        // Outer None is Esc on the key screen: back to the provider step.
        // Inner None is "no key needed" (local, or a keyless endpoint).
        if provider == "local" {
            return Some((None, false));
        }
        // The env var name: a custom endpoint already named its key env on
        // its own screen; a catalog provider is asked here.
        let (name, label) = match custom {
            // True custom endpoint (id is not a builtin): the handle derives
            // from the endpoint host. A builtin override keeps the catalog's
            // standard env name - the key did not move, only the URL did.
            Some(spec) if !crate::model::builtin_provider_id(&spec.name) => {
                let derived = spec
                    .key_env
                    .clone()
                    .filter(|v| !v.trim().is_empty())
                    .unwrap_or_else(|| custom_key_env(&spec.base_url));
                (derived, spec.label.clone())
            }
            _ => {
                let meta = pantheon_providers::catalog::provider(provider);
                let label = meta
                    .as_ref()
                    .map(|m| m.label.clone())
                    .unwrap_or_else(|| provider.to_string());
                // Default the env var to the provider's standard name (e.g.
                // OPENROUTER_API_KEY) and save the value into `<data_dir>/.env`
                // below instead of making the user export anything. The name is
                // still configurable through the custom-endpoint path.
                let name = meta.map(|m| m.key_env.clone()).unwrap_or_default();
                if name.trim().is_empty() {
                    return Some((None, false));
                }
                (name, label)
            }
        };
        match ensure_key_value(data_dir, &name, &label, "esc back") {
            KeyEntry::Back => None,
            KeyEntry::Saved => Some((Some(name), true)),
            KeyEntry::Skipped => Some((Some(name), false)),
        }
    }

    /// The owner-approved Recommended default: Terminal, Files, native
    /// Memory, Skills, Tasks, and Ask User. Every other group is written off
    /// explicitly; absent `[tools]` would mean all-on at runtime and is never
    /// used for this path.
    fn conservative_tools() -> Vec<ToolGroup> {
        vec![
            ToolGroup::Terminal,
            ToolGroup::Files,
            ToolGroup::Memory,
            ToolGroup::Skills,
            ToolGroup::Tasks,
            ToolGroup::AskUser,
        ]
    }

    fn conservative_skipped() -> Vec<ToolGroup> {
        let enabled = conservative_tools();
        ToolGroup::all()
            .iter()
            .copied()
            .filter(|group| !enabled.contains(group))
            .collect()
    }

    /// Read-only dependency detection for Recommended. Missing packages are
    /// recorded as skipped; nothing is installed. If the wait itself fails,
    /// fail closed and say so on Review rather than claiming a clean check.
    fn detect_recommended_skill_deps() -> Vec<String> {
        let chrome = Chrome::part("Review")
            .status("checking skill dependencies…")
            .subtitle("read-only detection · no packages are installed");
        crate::prompt::with_drawn_wait(chrome, || {
            pantheon_doctor::skill_deps::detect_all_skipped(&crate::setup_providers::detect_binary)
        })
        .unwrap_or_else(|| {
            crate::prompt::setup_error(
                "dependency check did not finish; every dependency is recorded as skipped",
            );
            pantheon_doctor::skill_deps::skill_deps()
                .iter()
                .map(|dep| dep.id.to_string())
                .collect()
        })
    }

    /// Recommended's short spine ends at Terminal. Apply the conservative
    /// set directly, disclose it on Review, and decline the gateway service
    /// unless the user explicitly installs it later with `pantheon init`.
    fn run_recommended(
        data_dir: &Path,
        provider: String,
        model: Option<String>,
        custom: Option<CustomProviderSpec>,
        api_key_env: Option<String>,
        key_written: bool,
        terminal: TerminalChoice,
    ) {
        crate::prompt::set_setup_section(Section::Review);
        let skill_deps_skipped = detect_recommended_skill_deps();
        commit(
            data_dir,
            SetupAnswers {
                provider: Some(provider),
                model,
                api_key_env,
                key_written,
                fallback_provider: None,
                fallback_model: None,
                tools: Some(conservative_tools()),
                websearch: None,
                browser: None,
                stt: None,
                tts: None,
                memory: Some(setup_providers::ProviderAnswer {
                    id: "native".to_string(),
                    ..Default::default()
                }),
                computer: None,
                key: None,
                custom_provider: custom,
                terminal_backend: Some(terminal.backend.as_str().to_string()),
                terminal_ssh_host: terminal.ssh_host,
                terminal_ssh_port: terminal.ssh_port,
                skipped_tools: conservative_skipped(),
                skipped_stt: false,
                skipped_tts: false,
                skill_deps_skipped,
                mcp_servers: Vec::new(),
                from_wizard: false,
            },
            Mode::Recommended,
            ServiceCommit::Decline,
        );
    }

    /// Full Setup: everything, skipping anything that does not apply. The
    /// Tools screen runs pre-ticked, and its answers gate the provider
    /// screens: browser, web search, and speech (STT+TTS) get their
    /// provider screens only when the group is on.
    fn run_full(
        data_dir: &Path,
        provider: String,
        model: Option<String>,
        custom: Option<CustomProviderSpec>,
        api_key_env: Option<String>,
        key_written: bool,
        terminal: TerminalChoice,
    ) {
        // The branch is computed, not assumed. After the Tools screen it is
        // recomputed, because the tool answers gate the provider screens:
        // browser, web search, and speech are tool groups, so their provider
        // screens exist only when the group is on.
        let mut answers = Answers {
            mode: Some(Mode::Full),
            ..Default::default()
        };
        let branch: Vec<Section> = sections(&answers);
        let wants = |s: Section| branch.contains(&s);

        // The Tools screen is one multi-select over every capability, and its
        // answer is the whole permission story: each selected group promotes
        // its normal operations, and there is no permissions screen. Session
        // search is default-on and hidden from the options.
        let tools = if wants(Section::Tools) {
            crate::prompt::set_setup_section(Section::Tools);
            pick_tools(data_dir)
        } else {
            // No branch may fall back to all-on behind the user's back.
            conservative_tools()
        };
        // Skip is per screen: a skipped group comes off `tools`, so the
        // shared setup path writes no section for it and the runtime never
        // registers the tool. `skipped` feeds the done summary.
        let mut tools = tools;
        let mut skipped: Vec<ToolGroup> = Vec::new();
        answers.browser_enabled = tools.contains(&ToolGroup::Browser);
        answers.web_search_enabled = tools.contains(&ToolGroup::WebSearch);
        answers.tts_enabled = tools.contains(&ToolGroup::Voice);
        answers.memory_enabled = tools.contains(&ToolGroup::Memory);
        answers.computer_use_enabled = tools.contains(&ToolGroup::ComputerUse);
        answers.extensions_enabled = tools.contains(&ToolGroup::Plugins);
        answers.skills_enabled = tools.contains(&ToolGroup::Skills);
        // The Gateway screen is Full-only: chat-surface tokens are a
        // power-user surface and stay out of Recommended entirely.
        answers.gateways_enabled = true;
        let branch: Vec<Section> = sections(&answers);
        crate::prompt::set_setup_branch(branch.clone(), false);
        let wants = |s: Section| branch.contains(&s);

        // Skill dependencies: third-party packages the skill library needs.
        // One screen with a status line per package (found/missing, which
        // skill needs it) and install-or-skip per missing item. Skipped ids
        // are recorded in `[skill_deps]` so `pantheon doctor` surfaces the
        // gap on a later run.
        let skill_deps_skipped = if wants(Section::SkillDeps) {
            crate::prompt::set_setup_section(Section::SkillDeps);
            run_skill_deps_screen_tui()
        } else {
            Vec::new()
        };

        let browser = if wants(Section::Browser) {
            crate::prompt::set_setup_section(Section::Browser);
            let pick = setup_providers::pick_provider(
                "Browser",
                "Choose the backend behind the browser tools",
                setup_providers::browser_providers(),
            );
            collect_pick_key(data_dir, &pick, "Browser");
            setup_providers::apply_pick(&mut tools, &mut skipped, ToolGroup::Browser, &pick)
        } else {
            None
        };

        let websearch = if wants(Section::WebSearch) {
            crate::prompt::set_setup_section(Section::WebSearch);
            let pick = setup_providers::pick_provider(
                "Web search",
                "Choose the provider behind the `web_search` tool. Esc does not skip: it leaves this group on the recommended default (TinyFish) with no key, so `web_search` stays unregistered until a key is set - use the Skip row to leave it unconfigured instead",
                setup_providers::websearch_providers(),
            );
            collect_pick_key(data_dir, &pick, "Web search");
            setup_providers::apply_pick(&mut tools, &mut skipped, ToolGroup::WebSearch, &pick)
        } else {
            None
        };

        // Speech is one tool group with two backends: STT first, then TTS. Skip is per
        // backend - a skipped backend writes no section, and the Voice group only comes
        // off when both are skipped. A cancelled pick falls back to the recommended
        // default.
        let voice = if wants(Section::Tts) {
            crate::prompt::set_setup_section(Section::Tts);
            let stt_pick = setup_providers::pick_provider(
                "Speech to text",
                "Choose the STT backend",
                setup_providers::stt_providers(),
            );
            let tts_pick = setup_providers::pick_provider(
                "Text to speech",
                "Choose the TTS backend",
                setup_providers::tts_providers(),
            );
            collect_pick_key(data_dir, &stt_pick, "Speech to text");
            collect_pick_key(data_dir, &tts_pick, "Text to speech");
            setup_providers::apply_voice_picks(&mut tools, &mut skipped, &stt_pick, &tts_pick)
        } else {
            setup_providers::VoicePicks::default()
        };

        let memory = if wants(Section::Memory) {
            crate::prompt::set_setup_section(Section::Memory);
            let pick = setup_providers::pick_provider(
                "Memory",
                "Choose a memory backend \u{2014} bring your own: pantheon memory backend scaffold NAME [http|stdio]",
                setup_providers::memory_providers(data_dir),
            );
            collect_pick_key(data_dir, &pick, "Memory");
            setup_providers::apply_pick(&mut tools, &mut skipped, ToolGroup::Memory, &pick)
        } else {
            None
        };

        // Computer use: the only driver is the CUA driver; the screen
        // detects it, offers the verified install, or skips.
        let computer = if wants(Section::ComputerUse) {
            crate::prompt::set_setup_section(Section::ComputerUse);
            let pick = setup_providers::pick_provider(
                "Computer use",
                "Choose the driver behind desktop control",
                setup_providers::computer_providers(),
            );
            setup_providers::apply_pick(&mut tools, &mut skipped, ToolGroup::ComputerUse, &pick)
        } else {
            None
        };

        // Extensions (Full only): MCP servers, plus the bundled-plugin
        // status line. Skip turns the Plugins group off - same as every
        // other provider screen: intentionally unconfigured means the
        // group comes off the enabled set and nothing is written.
        let mcp_servers = if wants(Section::Extensions) {
            crate::prompt::set_setup_section(Section::Extensions);
            match pick_extensions(data_dir) {
                Some(servers) => servers,
                None => {
                    apply_extensions_skip(&mut tools, &mut skipped);
                    Vec::new()
                }
            }
        } else {
            Vec::new()
        };

        // Gateway (Full only): chat-surface tokens for `gateway run`.
        // Both optional; the screen writes them straight to the secrets
        // store, never to config.toml.
        if wants(Section::Gateways) {
            crate::prompt::set_setup_section(Section::Gateways);
            pick_gateways(data_dir);
        }

        // The service-install permission screen: the last screen in Full
        // Setup, after every other screen. Declining is clean and never
        // re-asked; confirming installs via the shared `pantheon init`
        // plumbing.
        let service = if wants(Section::ServiceInstall) {
            crate::prompt::set_setup_section(Section::ServiceInstall);
            pick_gateway_service_install(data_dir)
        } else {
            ServiceCommit::None
        };

        commit(
            data_dir,
            SetupAnswers {
                provider: Some(provider),
                model,
                api_key_env,
                key_written,
                // Fallback chains live under `pantheon fallback`, never in
                // setup: these stay None so `run_setup` writes no fallback.
                fallback_provider: None,
                fallback_model: None,
                // The Tools screen's answer is the whole permission story:
                // each selected group promotes its normal operations, and
                // everything unselected stays on ask.
                tools: Some(tools),
                websearch,
                browser,
                stt: voice.stt,
                tts: voice.tts,
                memory,
                computer,
                key: None,
                custom_provider: custom,
                terminal_backend: Some(terminal.backend.as_str().to_string()),
                terminal_ssh_host: terminal.ssh_host,
                terminal_ssh_port: terminal.ssh_port,
                skipped_tools: skipped,
                skipped_stt: voice.skipped_stt,
                skipped_tts: voice.skipped_tts,
                skill_deps_skipped,
                mcp_servers,
                from_wizard: false,
            },
            Mode::Full,
            service,
        );
    }

    /// The wizard's "Skill dependencies" screen: one status line per
    /// third-party package the skill library needs (found/missing, source,
    /// which skill needs it), then install-or-skip per missing item.
    /// Returns the skipped ids for `[skill_deps].skipped`.
    fn run_skill_deps_screen_tui() -> Vec<String> {
        pantheon_doctor::skill_deps::run_skill_deps_screen(
            &mut |line: &str| println!("pantheon: {line}"),
            &mut |question: &str, def: bool| {
                crate::prompt::pick_confirm("Skill dependencies", question, def)
            },
            &mut pantheon_doctor::skill_deps::shell_install,
            &crate::setup_providers::detect_binary,
        )
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum ServiceCommit {
        None,
        Decline,
        Install,
    }

    fn tool_names(groups: &[ToolGroup]) -> String {
        groups
            .iter()
            .map(|group| group.label())
            .collect::<Vec<_>>()
            .join(", ")
    }

    fn review_key_status(answers: &SetupAnswers) -> String {
        if answers.key_written {
            return "written to .env at key entry — Enter here writes config.toml, not .env"
                .to_string();
        }
        match answers.api_key_env.as_deref() {
            Some(env)
                if std::env::var(env)
                    .map(|value| !value.trim().is_empty())
                    .unwrap_or(false) =>
            {
                format!("already available as {env}; Enter here writes config.toml, not .env")
            }
            Some(env) => {
                format!("no key value saved for {env}; Enter here writes config.toml, not .env")
            }
            None => "no API key needed; Enter here writes config.toml, not .env".to_string(),
        }
    }

    fn review_rows(
        data_dir: &Path,
        answers: &SetupAnswers,
        mode: Mode,
        service: ServiceCommit,
    ) -> Vec<(String, String)> {
        let model = match (&answers.provider, &answers.model) {
            (Some(provider), Some(model)) if !model.trim().is_empty() => {
                format!("{provider} / {model}")
            }
            (Some(provider), _) => format!("{provider} / no model selected"),
            _ => "none".to_string(),
        };
        let terminal = if let Some(backend) = answers.terminal_backend.as_deref() {
            if backend == "ssh" {
                format!(
                    "ssh ({})",
                    answers
                        .terminal_ssh_host
                        .as_deref()
                        .unwrap_or("host required")
                )
            } else {
                backend.to_string()
            }
        } else {
            Config::load(data_dir)
                .ok()
                .and_then(|cfg| cfg.terminal)
                .and_then(|terminal| terminal.backend)
                .unwrap_or_else(|| "unconfigured".to_string())
        };
        let enabled = answers.tools.clone().unwrap_or_default();
        let tools = match mode {
            Mode::Recommended => {
                "terminal, files, native memory, skills, tasks, ask user on; everything else off until enabled"
                    .to_string()
            }
            Mode::Full => format!("{} groups on; per-call approvals", enabled.len()),
            Mode::Blank => "all off".to_string(),
        };
        let mut skipped: Vec<String> = answers
            .skipped_tools
            .iter()
            .map(|group| group.label().to_string())
            .collect();
        if !answers.skill_deps_skipped.is_empty() {
            skipped.push(format!(
                "skill deps: {}",
                answers.skill_deps_skipped.join(", ")
            ));
        }
        let mut rows = vec![
            (
                "config".to_string(),
                Config::path(data_dir).display().to_string(),
            ),
            ("model".to_string(), model),
            ("key status".to_string(), review_key_status(answers)),
            ("terminal".to_string(), terminal),
            ("tools".to_string(), tools),
            (
                "tools on".to_string(),
                if enabled.is_empty() {
                    "none".to_string()
                } else {
                    tool_names(&enabled)
                },
            ),
            (
                "skipped".to_string(),
                if skipped.is_empty() {
                    "none".to_string()
                } else {
                    skipped.join(" · ")
                },
            ),
        ];
        match service {
            ServiceCommit::Install => rows.push((
                "service".to_string(),
                "install after the config write".to_string(),
            )),
            ServiceCommit::Decline => rows.push((
                "service".to_string(),
                "decline recorded on Enter · `pantheon init` installs later".to_string(),
            )),
            ServiceCommit::None => {}
        }
        rows
    }

    fn review_hint(answers: &SetupAnswers, mode: Mode, failed: bool) -> String {
        if failed {
            return "enter retries · esc closes setup; config may already be written".to_string();
        }
        match mode {
            Mode::Full => {
                "enter writes config.toml · esc cancels; earlier keys, tokens, and installs remain"
                    .to_string()
            }
            Mode::Recommended if answers.key_written => {
                "enter writes config.toml · esc cancels; keys already written to .env remain"
                    .to_string()
            }
            _ => "enter writes config.toml · esc cancels the write".to_string(),
        }
    }

    /// One drawn Review, then a drawn local write. Success falls straight
    /// into the session unless a helper left a non-routine notice, which gets
    /// the existing drawn Setup status screen first. Failure returns to this
    /// same Review with an error row. No success summary is printed between
    /// alternate-screen draws.
    fn commit(data_dir: &Path, mut answers: SetupAnswers, mode: Mode, service: ServiceCommit) {
        answers.from_wizard = true;
        // Start over enters commit directly rather than through run_spine;
        // give its drawn Review the same graph as the other commit paths.
        if mode == Mode::Blank {
            let graph_answers = Answers {
                mode: Some(mode),
                ..Default::default()
            };
            crate::prompt::set_setup_branch(sections(&graph_answers), false);
        }
        let mut error: Option<String> = None;
        loop {
            crate::prompt::set_setup_section(Section::Review);
            let mut rows = review_rows(data_dir, &answers, mode, service);
            if let Some(message) = &error {
                rows.push(("error".to_string(), message.clone()));
            }
            let hint = review_hint(&answers, mode, error.is_some());
            let approved = crate::prompt::review_with(
                Chrome::part("Review"),
                "Write this configuration?",
                rows,
                &hint,
            )
            .unwrap_or(false);
            if !approved {
                crate::prompt::clear_setup_log();
                return;
            }

            let status = if service == ServiceCommit::Install {
                "writing config.toml and installing the service…"
            } else {
                "writing config.toml…"
            };
            let wait = Chrome::part("Review")
                .status(status)
                .subtitle("local work · keep this window open until it finishes");
            let result = crate::prompt::with_drawn_wait(wait, || {
                crate::setup::run_setup_wizard(data_dir, answers.clone()).and_then(|cfg| {
                    match service {
                        ServiceCommit::Install => install_gateway_service(data_dir).map(|_| cfg),
                        ServiceCommit::Decline => {
                            record_service_install_declined(data_dir);
                            Ok(cfg)
                        }
                        ServiceCommit::None => Ok(cfg),
                    }
                })
            });
            match result {
                Some(Ok(_)) => {
                    // Quiet mode suppresses routine write output. Preserve
                    // any real helper notice (for example the HTTP memory
                    // export) on a drawn screen before clearing the collector.
                    crate::prompt::finish_setup_steps();
                    crate::prompt::clear_setup_log();
                    return;
                }
                Some(Err(message)) => error = Some(message),
                None => {
                    error = Some("the write did not finish; no success was reported".to_string())
                }
            }
        }
    }

    // ---------------------------------------------------------------------------
    // screens
    // ---------------------------------------------------------------------------

    fn setup_mode_items() -> Vec<Item> {
        vec![
            Item::new("Recommended setup", "recommended")
                .desc("provider, key, model, terminal; conservative tool default"),
            Item::new("Full walk", "full").desc("every screen, one by one"),
            Item::new("Set up later", "later").desc("no model, every tool group off"),
        ]
    }

    /// The first screen of a fresh install. Recommended is first and therefore
    /// preselected; Esc cancels without writing config.
    fn pick_setup_mode() -> Option<Mode> {
        let items = setup_mode_items();
        let chrome = Chrome::part("Setup")
            .question("How should Pantheon be set up?")
            .status("Recommended keeps keyed and cloud tool groups off until you enable them");
        crate::prompt::pick_with_hint(chrome, items, "↑↓ move · enter select · esc cancel").map(
            |value| match value.as_str() {
                "full" => Mode::Full,
                "later" => Mode::Blank,
                _ => Mode::Recommended,
            },
        )
    }

    /// The wizard's terminal screen answer. There is deliberately no
    /// `Default`: a fresh setup must receive an explicit Direct or SSH choice.
    #[derive(Debug, Clone)]
    struct TerminalChoice {
        backend: String,
        ssh_host: Option<String>,
        ssh_port: Option<u16>,
    }

    impl TerminalChoice {
        fn direct() -> Self {
            Self {
                backend: "direct".into(),
                ssh_host: None,
                ssh_port: None,
            }
        }

        fn ssh(host: String, port: Option<u16>) -> Self {
            Self {
                backend: "ssh".into(),
                ssh_host: Some(host),
                ssh_port: port,
            }
        }
    }

    /// The terminal screen: choose Direct (Local) or SSH, then collect the
    /// SSH host when needed. `None` is Esc: step back without writing. Saved
    /// settings are read through `Config::load`, so a legacy or broken config
    /// is refused with its own remediation rather than treated as a fresh
    /// Direct choice.
    fn pick_terminal(data_dir: &Path) -> Option<TerminalChoice> {
        use pantheon_exec::execution::TerminalBackend;

        let saved = match Config::load(data_dir) {
            Ok(cfg) => cfg.terminal,
            Err(e) if e.code == "CONFIG_OPEN" => None,
            Err(e) => {
                eprintln!("setup: refusing to change the terminal: {}", e.cause);
                eprintln!("setup: fix: {}", e.remediation);
                return None;
            }
        };
        let existing_backend = saved.as_ref().and_then(|s| s.backend.clone());
        let existing_host = saved.as_ref().and_then(|s| s.ssh_host.clone());
        let existing_port = saved.as_ref().and_then(|s| s.ssh_port);
        if let Some(name) = existing_backend.as_deref() {
            if TerminalBackend::parse(name).is_none() {
                eprintln!(
                    "setup: saved terminal backend {name:?} is invalid; choose Direct or SSH explicitly"
                );
                return None;
            }
        }

        let backend = pick_terminal_backend(existing_backend.as_deref())?;
        if backend == "keep" {
            // Keep is offered only when a valid saved backend exists. Do not
            // use unwrap_or_default here: absence is not permission to run Direct.
            let backend = existing_backend?;
            return Some(TerminalChoice {
                backend,
                ssh_host: existing_host,
                ssh_port: existing_port,
            });
        }
        match TerminalBackend::parse(&backend)? {
            TerminalBackend::Direct => Some(TerminalChoice::direct()),
            TerminalBackend::Ssh => pick_terminal_ssh(existing_host.as_deref(), existing_port),
        }
    }

    /// SSH's setup: ask for a non-empty host, then probe the connection. The
    /// host is `user@host`, with an optional `:port`. An empty answer keeps
    /// the saved host on a rerun, and steps back on a fresh install. A failed
    /// probe offers retry or an explicit Keep SSH; it never switches to Direct.
    fn pick_terminal_ssh(
        existing_host: Option<&str>,
        existing_port: Option<u16>,
    ) -> Option<TerminalChoice> {
        let placeholder = match existing_host {
            Some(host) => format!("{host} (enter to keep)"),
            None => "user@host".to_string(),
        };
        let chrome = Chrome::part("Terminal")
            .question("SSH host")
            .subtitle("Where shell commands run. Key-based login only, no password prompt.");
        let typed = crate::prompt::text_with(chrome, &placeholder);
        let (host, port) = match typed.as_deref().map(str::trim) {
            Some("") if existing_host.is_some() => {
                (existing_host.unwrap().to_string(), existing_port)
            }
            Some(text) if !text.is_empty() => parse_ssh_host(text)?,
            _ => return None,
        };
        if !pantheon_exec::execution::valid_ssh_host(&host) || port == Some(0) {
            eprintln!("setup: SSH requires a valid, non-empty host and a non-zero port");
            return None;
        }

        let mut probe = pantheon_exec::execution::probe_ssh(Some(&host), port);
        while !probe.ok {
            match pick_terminal_probe_failed(
                first_sentence(&probe.reason),
                "check the host, the port, and the key, then retry",
            ) {
                Some(action) if action == "retry" => {
                    probe = pantheon_exec::execution::probe_ssh(Some(&host), port);
                }
                Some(action) if action == "keep" => {
                    return Some(TerminalChoice::ssh(host, port));
                }
                _ => return None,
            }
        }
        Some(TerminalChoice::ssh(host, port))
    }

    /// Split `user@host` or `user@host:port` into host and port. A
    /// trailing `:digits` is the port; anything else is the host
    /// verbatim, so an IPv6 literal or a bare hostname passes through.
    fn parse_ssh_host(text: &str) -> Option<(String, Option<u16>)> {
        let text = text.trim();
        if text.is_empty() {
            return None;
        }
        if let Some((host, port)) = text.rsplit_once(':') {
            if !host.is_empty() && !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) {
                return match port.parse::<u16>() {
                    Ok(port) if port != 0 => Some((host.to_string(), Some(port))),
                    _ => None,
                };
            }
        }
        Some((text.to_string(), None))
    }

    /// First sentence of a probe reason, for a status line.
    fn first_sentence(text: &str) -> &str {
        let end = text.find(". ").map(|i| i + 1).unwrap_or(text.len());
        text[..end].trim()
    }

    /// The two terminal rows and the cursor's starting row. Fresh setup has
    /// no saved radio selection: the cursor is only a navigation aid, and the
    /// operator must press Enter on Local or SSH to make a choice. On a rerun
    /// a valid saved backend carries the radio and a Keep current row is added.
    fn terminal_backend_items(existing: Option<&str>) -> (Vec<Item>, usize) {
        use pantheon_exec::execution::TerminalBackend;

        let current = existing.and_then(TerminalBackend::parse);
        let mut items = vec![
            Item::new("Local", TerminalBackend::Direct.as_str())
                .desc(TerminalBackend::Direct.description())
                .radio(current == Some(TerminalBackend::Direct)),
            Item::new("SSH", TerminalBackend::Ssh.as_str())
                .desc(TerminalBackend::Ssh.description())
                .radio(current == Some(TerminalBackend::Ssh)),
        ];
        let initial = match (existing, current) {
            (Some(_), Some(backend)) => {
                let label = match backend {
                    TerminalBackend::Direct => "local",
                    TerminalBackend::Ssh => "ssh",
                };
                items.push(
                    Item::new(format!("Keep current ({label})"), "keep")
                        .desc("Leave existing terminal configuration unchanged"),
                );
                items.len() - 1
            }
            _ => 0,
        };
        (items, initial)
    }

    fn pick_terminal_backend(existing: Option<&str>) -> Option<String> {
        let (items, initial) = terminal_backend_items(existing);
        let chrome = Chrome::part("Terminal")
            .question("Select terminal backend")
            .subtitle("Choose Direct (Local) or SSH explicitly; no backend is assumed.");
        crate::prompt::pick_compact(chrome, items, "↑↓ move · enter select · esc back", initial)
    }

    /// A failed SSH probe: retry or explicitly keep the selected SSH transport.
    /// There is no Direct fallback row and no implicit transport change.
    fn pick_terminal_probe_failed(reason_line: &str, retry_fix: &str) -> Option<String> {
        let items = vec![
            Item::new("Fix it and retry the probe", "retry").desc(retry_fix.to_string()),
            Item::new("Keep SSH anyway", "keep")
                .desc("SSH commands will fail until the connection is fixed"),
        ];
        let chrome = Chrome::part("Terminal")
            .question("Backend check failed")
            .subtitle(reason_line.to_string());
        crate::prompt::pick_compact(chrome, items, "↑↓ move · enter select · esc back", 0)
    }

    /// The provider picker. `router` is filtered out of the selectable
    /// list in the catalog, because "development endpoints are not
    /// offered" is a product decision. No provider carries the catalog's
    /// recommended marker; the shortlist order is curation, not a default.
    /// A post-selection note for a provider, if one applies. Kept separate
    /// from the picker so the wording is unit-testable without the TUI.
    fn provider_note(provider: &str) -> Option<&'static str> {
        if provider == "nous" {
            Some("note: the Nous Portal primarily uses OAuth; NOUS_API_KEY covers the inference API / evaluation tier, check the Portal docs if auth fails")
        } else {
            None
        }
    }

    /// The first-run shortlist: a handful of providers a newcomer can pick
    /// between without knowing the field, then "Show all" for the rest.
    /// No provider carries the catalog's recommended marker, so this order
    /// is curation, not a default: nous sits last rather than leading.
    /// Ids not in the catalog are skipped, so the list never shows a dead row.
    fn provider_shortlist() -> Vec<String> {
        ["openrouter", "anthropic", "openai", "local", "nous"]
            .iter()
            .map(|s| s.to_string())
            .collect()
    }

    /// What key a provider needs, for the picker's description line. Local
    /// needs none; everyone else names their env var. Test-only now:
    /// the live rows carry the key env var in their meta column instead.
    #[cfg(test)]
    fn provider_key_hint(m: &pantheon_providers::catalog::ProviderMeta) -> String {
        if m.id == "local" || m.id == "lmstudio" {
            "no key needed".to_string()
        } else if m.key_env.is_empty() {
            "key required".to_string()
        } else {
            format!("needs {}", m.key_env)
        }
    }

    /// The provider's one-line description: a curated, hardcoded blurb per
    /// id. Empty means the row shows no description - an honest omission
    /// beats a generic placeholder that distinguishes nothing. Never a
    /// price claim: the old [paid] / [cheap] / [free] tags are gone.
    fn provider_blurb(id: &str) -> &'static str {
        match id {
            "nous" => "Many models through one account",
            "openrouter" => "Access hundreds of models through one account",
            "anthropic" => "Claude models with API access",
            "openai" => "GPT models and Codex integration",
            "local" => "Run AI models locally on your machine",
            "google" => "Gemini models through Google's API",
            "vertex" => "Gemini and enterprise model access",
            "deepseek" => "DeepSeek reasoning and coding models",
            "xai" => "Grok models through direct API access",
            "qwen" => "Qwen models and Coding Plan",
            "moonshot" => "Kimi models and Coding Plan",
            "minimax" => "MiniMax models and subscription access",
            "zhipu" => "GLM models and coding capabilities",
            "mimo" => "MiMo reasoning and general-purpose models",
            "upstage" => "Solar language models",
            "huggingface" => "Inference across supported model providers",
            "fireworks" => "High-performance hosted model inference",
            "nvidia-nim" => "NVIDIA-optimized model inference",
            "bedrock" => "Models through Amazon Web Services",
            "azure" => "Models through Microsoft Azure",
            "lmstudio" => "Local inference through a desktop interface",
            "groq" => "Fast hosted inference",
            "mistral" => "Mistral models through direct API access",
            "cerebras" => "Fast hosted inference",
            "cohere" => "Command models through direct API access",
            "perplexity" => "Search-grounded models",
            "cloudflare" => "Hosted model inference on Workers AI",
            "tokenrouter" => "Multi-provider model routing",
            _ => "",
        }
    }

    /// Which group a provider belongs to in the full list. The groups
    /// are the curated groups: Direct API providers, Aggregators and gateways, Cloud
    /// and inference infrastructure, Local and self-hosted. No provider
    /// Pantheon supports is in the Subscription and OAuth group: GitHub
    /// Copilot, OpenAI Codex, Qwen Coding Plan, MiniMax Coding Plan and
    /// OpenCode Go are not in the catalog, so that group is not shown
    /// at all rather than shown empty.
    fn provider_group(id: &str) -> &'static str {
        match id {
            "google" | "vertex" | "deepseek" | "xai" | "qwen" | "moonshot" | "minimax"
            | "zhipu" | "mimo" | "upstage" | "groq" | "mistral" | "cohere" | "perplexity" => {
                "Direct API providers"
            }
            "openrouter" | "huggingface" | "tokenrouter" | "nous" => "Aggregators and gateways",
            "fireworks" | "together" | "novita" | "nvidia-nim" | "deepinfra" | "nebius" | "gmi"
            | "bedrock" | "azure" | "cloudflare" | "cerebras" | "sambanova" | "bai"
            | "experiential" | "agnes" | "xkiro" => "Cloud and inference infrastructure",
            "local" | "lmstudio" => "Local and self-hosted",
            _ => "Direct API providers",
        }
    }

    /// The order providers appear inside a group: the curated order first,
    /// then the rest of the catalog alphabetically by label, so a
    /// provider not named still shows up instead of being hidden.
    fn provider_group_order(id: &str) -> usize {
        match id {
            "google" => 0,
            "vertex" => 1,
            "deepseek" => 2,
            "xai" => 3,
            "qwen" => 4,
            "moonshot" => 5,
            "minimax" => 6,
            "zhipu" => 7,
            "mimo" => 8,
            "upstage" => 9,
            "openrouter" => 0,
            "huggingface" => 1,
            "fireworks" => 0,
            "together" => 1,
            "novita" => 2,
            "nvidia-nim" => 3,
            "deepinfra" => 4,
            "nebius" => 5,
            "gmi" => 6,
            "bedrock" => 7,
            "azure" => 8,
            "local" => 0,
            "lmstudio" => 1,
            _ => 100,
        }
    }

    /// Auth kind for the row's tag. Only the exception is marked: keyed
    /// rows already name their env var in the meta column, so an [API key]
    /// tag on every row is noise. Keyless rows carry [no key].
    fn provider_auth_tag(m: &pantheon_providers::catalog::ProviderMeta) -> &'static str {
        if m.id == "local" || m.id == "lmstudio" || m.key_env.is_empty() {
            "no key"
        } else {
            ""
        }
    }

    /// One provider row: the label, the curated description, the auth kind
    /// as the right tag, and the exact key env var as the trailing
    /// column. The recommended provider's description carries the
    /// marker, so it reads as a recommendation, not a price.
    fn provider_item(m: &pantheon_providers::catalog::ProviderMeta) -> Item {
        let mut item = Item::new(m.label.clone(), m.id.clone())
            .desc(provider_blurb(&m.id))
            .tag(provider_auth_tag(m));
        if !m.key_env.is_empty() {
            item = item.meta(m.key_env.clone());
        }
        if m.recommended {
            item = item.desc(format!("recommended · {}", provider_blurb(&m.id)));
        }
        item
    }

    /// The full provider list, grouped with headers: the curated groups in
    /// their order, providers in group order inside each, then the Custom
    /// endpoint row at the end. Every selectable provider in the catalog
    /// appears exactly once.
    fn provider_group_items(providers: &[pantheon_providers::catalog::ProviderMeta]) -> Vec<Item> {
        const GROUPS: [&str; 4] = [
            "Direct API providers",
            "Aggregators and gateways",
            "Cloud and inference infrastructure",
            "Local and self-hosted",
        ];
        let mut items = Vec::new();
        for group in GROUPS {
            let mut group_providers: Vec<&pantheon_providers::catalog::ProviderMeta> = providers
                .iter()
                .filter(|p| provider_group(&p.id) == group)
                .collect();
            if group_providers.is_empty() {
                continue;
            }
            group_providers.sort_by_key(|p| (provider_group_order(&p.id), p.label.clone()));
            items.push(Item::new(group, "__header__").header());
            items.extend(group_providers.iter().map(|p| provider_item(p)));
        }
        items.push(
            Item::new("Custom endpoint", "custom")
                .desc("An OpenAI-compatible endpoint you provide")
                .tag("API key"),
        );
        items
    }

    /// Pick a model provider. Returns the provider id plus, for the Custom row or an
    /// edited preset URL, the endpoint spec `run_setup` persists to
    /// `[custom_providers.<id>]` - the in-memory registration doesn't survive the
    /// process, so the config has to carry the endpoint.
    ///
    /// Existing custom endpoints appear as ordinary rows below the presets; the
    /// Custom row creates a new one without overwriting an existing `custom` id.
    ///
    /// The first screen is a shortlist with a "Show all providers..." row, so a
    /// first-run user doesn't face 35 rows. `router` is filtered out of the full list
    /// as a dev endpoint.
    /// The provider step: a shortlist first, then the full list or custom
    /// endpoint form. Full walk adds the catalog Base URL field; Recommended
    /// keeps the catalog default and skips that field.
    ///
    /// Returns the provider id, the custom endpoint spec when one was typed,
    /// and a note to show on the next screen. Esc on the shortlist leaves the
    /// step; Esc on the base-URL field or in the full list comes back here, so
    /// a wrong turn never costs the answer already given.
    fn pick_provider() -> Option<(String, Option<CustomProviderSpec>, String)> {
        pick_provider_for_mode(Mode::Full)
    }

    fn skip_catalog_base_url(mode: Mode) -> bool {
        mode == Mode::Recommended
    }

    fn pick_provider_for_mode(mode: Mode) -> Option<(String, Option<CustomProviderSpec>, String)> {
        loop {
            let mut items: Vec<Item> = provider_shortlist()
                .iter()
                .filter_map(|id| pantheon_providers::catalog::provider(id))
                .map(|m| provider_item(&m))
                .collect();
            items.push(Item::new("Show all providers…", "__show_all__"));
            items.push(
                Item::new("Custom endpoint", "custom")
                    .desc("an OpenAI-compatible endpoint you provide"),
            );
            let chrome = Chrome::part("Agent").answer("part", "provider");
            let chosen = crate::prompt::pick_with_hint(
                chrome,
                items,
                "↑↓ move · type to filter · enter select · esc back",
            )?;
            if chosen == "__show_all__" {
                match pick_provider_full(mode) {
                    Some(pair) => return Some(pair),
                    None => continue,
                }
            }
            if chosen == "custom" {
                match pick_custom_provider() {
                    Some(pair) => return Some(pair),
                    None => continue,
                }
            }
            let id = chosen.as_str();
            // Notes for the next screen. A `println!` between two screens is
            // wiped by the next draw, so a note is data here.
            let mut notes: Vec<String> = Vec::new();
            if let Some(note) = provider_note(id) {
                notes.push(note.to_string());
            }
            if id == "local" && !crate::setup_providers::detect_binary("command -v ollama") {
                notes.push(
                    "Ollama was not found on PATH: install it, run `ollama serve`, then `ollama pull <model>`"
                        .to_string(),
                );
            }
            // Recommended uses the catalog default and never draws this
            // screen. Custom endpoints took their URL form above instead.
            if skip_catalog_base_url(mode) {
                return Some((id.to_string(), None, notes.join("  ·  ")));
            }
            if let Some(pair) = pick_provider_base_url(id, notes.join("  ·  ")) {
                return Some(pair);
            }
            continue;
        }
    }

    /// Full-walk Base URL field shared by the shortlist and full list. An
    /// edit becomes a visible override row, never a silent fork.
    fn pick_provider_base_url(
        id: &str,
        note: String,
    ) -> Option<(String, Option<CustomProviderSpec>, String)> {
        let meta = pantheon_providers::catalog::provider(id);
        let base = meta
            .as_ref()
            .map(|m| m.base_url.clone())
            .unwrap_or_default();
        let typed = crate::prompt::text_with(
            Chrome::part("Agent")
                .answer("provider", id)
                .status(note.clone()),
            &format!("Base URL for {id} (Enter keeps {base})"),
        )?;
        let typed = typed.trim();
        let url = if typed.is_empty() {
            base.clone()
        } else {
            crate::model::normalize_base_url(typed)
        };
        if url == base || base.is_empty() {
            return Some((id.to_string(), None, note));
        }
        let api = meta
            .as_ref()
            .map(|m| m.api_mode)
            .unwrap_or(pantheon_providers::catalog::ApiMode::OpenAi);
        let api_mode = match api {
            pantheon_providers::catalog::ApiMode::Anthropic => "anthropic",
            _ => "openai",
        }
        .to_string();
        let spec = CustomProviderSpec {
            name: id.to_string(),
            label: format!("{id} (override)"),
            base_url: url,
            api_mode,
            key_env: None,
        };
        pantheon_providers::catalog::register_custom_provider(
            pantheon_providers::catalog::ProviderMeta {
                id: id.into(),
                label: format!("{id} (override)"),
                base_url: spec.base_url.clone(),
                api_mode: api,
                base_env: String::new(),
                key_env: String::new(),
                key_header: String::new(),
                models: Vec::new(),
                prominent: false,
                recommended: false,
                dev: false,
                tag: "override".into(),
                auth_command: None,
                auth_refresh_ms: None,
                reserved: false,
                allowed_params: vec![],
                oauth_apps: vec![],
                sigv4: false,
                reasoning_map: Default::default(),
            },
        );
        Some((id.to_string(), Some(spec), note))
    }

    /// The expanded provider list: every selectable provider, grouped
    /// with headers, plus Custom endpoint at the end. Esc returns to
    /// the shortlist. Typing filters the flat list, headers hidden.
    fn pick_provider_full(mode: Mode) -> Option<(String, Option<CustomProviderSpec>, String)> {
        let providers = pantheon_providers::catalog::selectable_providers();
        let items = provider_group_items(&providers);
        let chrome = Chrome::part("Agent")
            .answer("part", "provider")
            .status("every provider Pantheon supports  ·  esc goes back to the shortlist");
        let chosen = crate::prompt::pick_with(chrome, items)?;
        if chosen == "custom" {
            return pick_custom_provider();
        }
        // Nous honesty: the Portal primarily uses OAuth, so a static key may
        // not be the whole auth story. The note is shown on the next screen,
        // where a `println!` between screens would be wiped.
        let mut notes: Vec<String> = Vec::new();
        if let Some(note) = provider_note(&chosen) {
            notes.push(note.to_string());
        }
        if chosen == "local" && !crate::setup_providers::detect_binary("command -v ollama") {
            notes.push(
                "Ollama was not found on PATH: install it, run `ollama serve`, then `ollama pull <model>`"
                    .to_string(),
            );
        }
        let note = notes.join("  ·  ");
        if skip_catalog_base_url(mode) {
            return Some((chosen, None, note));
        }
        pick_provider_base_url(&chosen, note)
    }

    /// First free custom id: `custom`, then `custom-2`, .... Picking an unused id keeps
    /// a new endpoint from overwriting an existing one.
    fn free_custom_name() -> String {
        if pantheon_providers::catalog::provider("custom").is_none() {
            return "custom".to_string();
        }
        let mut n = 2u32;
        loop {
            let cand = format!("custom-{n}");
            if pantheon_providers::catalog::provider(&cand).is_none() {
                return cand;
            }
            n += 1;
        }
    }

    /// Derive the key handle from the endpoint host:
    /// `https://api.example.com/v1` → `CUSTOM_API_EXAMPLE_COM_API_KEY`.
    /// Host-derived, so two customs never share a var and the name says
    /// where the key goes.
    fn custom_key_env(base_url: &str) -> String {
        let host = base_url
            .split("://")
            .nth(1)
            .unwrap_or(base_url)
            .split('/')
            .next()
            .unwrap_or("");
        let mut slug = String::new();
        for c in host.chars() {
            if c.is_ascii_alphanumeric() {
                slug.push(c.to_ascii_uppercase());
            } else if !slug.ends_with('_') {
                slug.push('_');
            }
        }
        let slug = slug.trim_matches('_');
        if slug.is_empty() {
            "CUSTOM_API_KEY".to_string()
        } else {
            format!("CUSTOM_{slug}_API_KEY")
        }
    }

    /// The Custom endpoint flow: base URL, wire format, display name, then
    /// the key value on the next screen. Registered through the same path
    /// `pantheon provider add` uses, so a custom endpoint set up in the
    /// wizard is a real catalog entry and not a string only this wizard
    /// remembers.
    fn pick_custom_provider() -> Option<(String, Option<CustomProviderSpec>, String)> {
        let raw = crate::prompt::text_with(
            Chrome::part("Agent")
                .answer("part", "custom endpoint")
                .status(
                "an OpenAI-compatible endpoint you provide  ·  esc goes back to the provider list",
            ),
            "https://api.example.com/v1",
        )?;
        if raw.trim().is_empty() {
            return None;
        }
        let url = crate::model::normalize_base_url(raw.trim());
        let name = free_custom_name();
        let id_note = if name == "custom" {
            String::new()
        } else {
            format!("the id 'custom' is taken, so this endpoint is named '{name}'")
        };
        // Wire format. Auto sniffs the URL just typed; Gemini rides the
        // OpenAI wire through Google's compatibility endpoint, so it needs
        // no special transport.
        let chrome = Chrome::part("Agent")
            .answer("endpoint", url.clone())
            .answer("id", name.clone())
            .status(id_note);
        let api_mode = match crate::prompt::pick_with(
            chrome,
            vec![
                Item::new("Auto-detect", "auto")
                    .desc("Anthropic host → /messages, otherwise /chat/completions"),
                Item::new("OpenAI-compatible", "openai").desc("OpenAI-style /v1 API"),
                Item::new("Anthropic", "anthropic").desc("Anthropic Messages API"),
                Item::new("Gemini", "gemini").desc("Google's OpenAI-compatible endpoint"),
            ],
        )?
        .as_str()
        {
            "anthropic" => pantheon_providers::catalog::ApiMode::Anthropic,
            "auto" => crate::model::sniff_wire_mode(&url),
            _ => pantheon_providers::catalog::ApiMode::OpenAi,
        };
        // No key-env prompt: the handle derives from the host and the value
        // is collected on the key screen.
        let key_env: Option<String> = None;
        // Display name. Required, not derived: two custom endpoints would
        // both have been "Custom endpoint (custom)" / "custom-2", which is
        // exactly the indistinguishable case the composer shows. An empty
        // answer re-prompts; esc goes back to the provider list.
        let label = loop {
            let typed = crate::prompt::text_with(
                Chrome::part("Agent")
                    .answer("endpoint", url.clone())
                    .answer("id", name.clone())
                    .status("a display name is required - this is what the composer shows"),
                "e.g. My Cerebras",
            )?;
            let typed = typed.trim().to_string();
            if !typed.is_empty() {
                break typed;
            }
        };
        pantheon_providers::catalog::register_custom_provider(
            pantheon_providers::catalog::ProviderMeta {
                id: name.clone(),
                label: label.clone(),
                base_url: url.clone(),
                api_mode,
                base_env: String::new(),
                key_env: String::new(),
                key_header: String::new(),
                models: Vec::new(),
                prominent: true,
                recommended: false,
                dev: false,
                tag: "custom".into(),
                auth_command: None,
                auth_refresh_ms: None,
                reserved: false,
                allowed_params: vec![],
                oauth_apps: vec![],
                sigv4: false,
                reasoning_map: Default::default(),
            },
        );
        let spec = CustomProviderSpec {
            name: name.clone(),
            label,
            base_url: url,
            api_mode: match api_mode {
                pantheon_providers::catalog::ApiMode::Anthropic => "anthropic".to_string(),
                _ => "openai".to_string(),
            },
            key_env,
        };
        Some((name, Some(spec), String::new()))
    }

    /// Curated catalog entries normalized for the live-list merge.
    fn curated_rows(
        m: &pantheon_providers::catalog::ProviderMeta,
    ) -> Vec<crate::model_catalog::CatalogModel> {
        m.models
            .iter()
            .map(|mm| crate::model_catalog::CatalogModel {
                id: mm.model.clone(),
                context_limit: mm.context_limit.map(u64::from),
                input_per_mtok_usd: mm.cost.input_per_mtok_usd,
                output_per_mtok_usd: mm.cost.output_per_mtok_usd,
                vision: Some(mm.vision),
                reasoning: Some(mm.reasoning),
            })
            .collect()
    }

    /// Resolve a key env var's value from the process environment. The
    /// wizard stores the env var *name*, never the key, so the live model
    /// fetch reads the value the user has already exported. An unset or
    /// empty var yields an empty string, which degrades the fetch to
    /// keyless rather than sending a bogus `Bearer`.
    fn resolve_key(key_env: Option<&str>) -> String {
        key_env
            .and_then(|n| std::env::var(n).ok())
            .unwrap_or_default()
            .trim()
            .to_string()
    }

    fn pick_model(
        provider: &str,
        _custom: Option<&CustomProviderSpec>,
        key_env: Option<&str>,
        provider_note: &str,
    ) -> Option<String> {
        let meta = pantheon_providers::catalog::provider(provider);
        let label = meta
            .as_ref()
            .map(|m| m.label.clone())
            .unwrap_or_else(|| provider.to_string());
        // The screen's header: which provider this model belongs to, and which
        // env var held the key, so the answer given two screens ago is still
        // visible here.
        let chrome = Chrome::part("Agent")
            .answer("provider", label.clone())
            .answer("key", key_env.unwrap_or("none"));
        let base_url = meta
            .as_ref()
            .map(|m| m.base_url.clone())
            .unwrap_or_default();
        let api_mode = meta
            .as_ref()
            .map(|m| m.api_mode)
            .unwrap_or(pantheon_providers::catalog::ApiMode::OpenAi);
        let curated = meta.as_ref().map(curated_rows).unwrap_or_default();

        // Live list, fetched *with* the key so a keyed endpoint (the router,
        // most hosted providers) returns its real models instead of a 401
        // that would drop the wizard back to curated-only. Keyless is the
        // fallback for endpoints that serve /models without a key when the
        // var is unset. The key doubles as a validation call: a 401 here
        // means the key is wrong or missing, and the note says so.
        let key = resolve_key(key_env);
        let key_name = key_env.unwrap_or("the API key");
        // The fetch runs on its own thread while a screen waits for it: this is
        // the one step that is not a question, and a fetch with no screen looks
        // like a hung terminal for as long as the HTTP timeout. Esc drops to the
        // curated list instead of waiting it out.
        let (tx, rx) = std::sync::mpsc::channel();
        {
            let base = base_url.clone();
            let key = key.clone();
            std::thread::spawn(move || {
                let result = if key.is_empty() {
                    Err(crate::model_catalog::FetchError::Auth)
                } else {
                    crate::model_catalog::fetch_live_models_keyed(&base, &key, api_mode)
                };
                let _ = tx.send(result);
            });
        }
        let wait = Chrome::part("Agent")
            .answer("provider", label.clone())
            .status(format!("fetching models from {label}…"));
        let fetched = crate::prompt::wait_with(wait, rx);
        let (live, note): (Vec<crate::model_catalog::LiveModel>, Option<String>) = match fetched {
            None => (
                Vec::new(),
                Some("using the curated list; the live fetch was cancelled".to_string()),
            ),
            Some(Err(crate::model_catalog::FetchError::Auth)) if !key.is_empty() => {
                // A key was sent and the endpoint refused it. Saying
                // "rejected" is the honest signal; "not set" would send the
                // user to export a key they already have.
                (
                    Vec::new(),
                    Some(format!(
                        "the {label} key was rejected (401); check {key_name} is correct"
                    )),
                )
            }
            Some(Err(crate::model_catalog::FetchError::Auth)) => {
                // No key at all: try keyless. A keyless provider (local)
                // must not be blamed on an unset API key; the endpoint
                // simply did not answer with a model list.
                match crate::model_catalog::fetch_live_models(&base_url) {
                    Ok(l) => (l, None),
                    Err(_) if key_env.is_none() => (
                        Vec::new(),
                        Some(format!(
                            "could not list models from {label} at {base_url}; name the model to use"
                        )),
                    ),
                    Err(_) => (
                        Vec::new(),
                        Some(format!(
                            "{key_name} is not set; export it or paste it during setup to load the full list"
                        )),
                    ),
                }
            }
            Some(Err(e)) => (
                Vec::new(),
                Some(format!("live list unavailable ({})", e.kind())),
            ),
            Some(Ok(list)) => (list, None),
        };

        let rows = crate::model_catalog::merge_model_rows(&curated, &live);

        let mut items: Vec<Item> = Vec::new();
        for row in rows.iter() {
            let mut item = Item::new(row.id.clone(), format!("{provider}/{}", row.id));
            // Context and price go on their own dim line, not the right tag,
            // so a long "131k · $0.15 in / $0.60 out" never clips against
            // the model id on a narrow terminal.
            if let Some(m) = crate::model_catalog::row_meta(row) {
                item = item.meta(m);
            }
            items.push(item);
        }
        if items.is_empty() {
            // No rows at all - neither curated nor fetchable. The generic
            // adapter is the path and the model name is a free-text answer.
            // Inventing a list here would be the fake configuration the spec
            // forbids. Why the list is empty is the status line, not the
            // placeholder: a placeholder is not a place for a sentence.
            let mut status = format!("{label} has no listed models - name the model to use");
            for extra in [note.clone().unwrap_or_default(), provider_note.to_string()] {
                if !extra.is_empty() {
                    status.push_str("  ·  ");
                    status.push_str(&extra);
                }
            }
            let name = crate::prompt::text_with(chrome.status(status), "model id")?;
            let name = name.trim().to_string();
            if name.is_empty() {
                return None;
            }
            // Bare model name: setup pairs it with the provider.
            return Some(name);
        }
        let mut status = provider_note.to_string();
        if let Some(n) = &note {
            if !status.is_empty() {
                status.push_str("  ·  ");
            }
            status.push_str(n);
        }
        let chosen = crate::prompt::pick_with(chrome.status(status), items)?;
        // The picker's value is "provider/model", which is how the row was built
        // so the filter can match either half. `setup` composes the pair
        // itself, so strip the prefix or the config ends up as
        // "openai/openai/gpt-4o" and no provider resolves.
        Some(match chosen.split_once('/') {
            Some((_, m)) => m.to_string(),
            None => chosen,
        })
    }

    /// The Tools screen: one multi-select over the supported tool groups.
    /// Esc keeps the selection exactly as edited on this screen; a confirmed
    /// empty selection turns every group off. Session search stays on and is
    /// not listed.
    fn pick_tools(data_dir: &Path) -> Vec<ToolGroup> {
        let items: Vec<Item> = ToolGroup::all()
            .iter()
            .map(|g| Item::new(g.label(), g.key()).desc(tool_group_desc(*g)))
            .collect();
        // Seeded from `[tools]`: a group the operator turned off stays off, so
        // the checklist is a view of the config rather than a reset of it. With
        // no `[tools]` section the first run keeps the wizard's own default -
        // everything on but Extensions (MCP/plugin servers), which would force
        // an MCP screen into a first run.
        let initial: Vec<ToolGroup> = enabled_tools(data_dir);
        let preselected: Vec<&str> = initial.iter().map(|g| g.key()).collect();
        let chrome = Chrome::part("Tools").status(
            "space toggles  ·  enter confirms  ·  session search stays on and is not listed",
        );
        match crate::prompt::pick_many_with(chrome, items, &preselected) {
            Some(checked) => checked.iter().filter_map(|k| ToolGroup::parse(k)).collect(),
            // A terminal error is not permission to reset unticks to all-on.
            None => initial,
        }
    }

    /// The groups this config has on, for the Tools screen's preselection.
    fn enabled_tools(data_dir: &Path) -> Vec<ToolGroup> {
        let cfg = Config::load(data_dir).ok();
        let section = cfg.as_ref().and_then(|c| c.tools.as_ref());
        ToolGroup::all()
            .iter()
            .cloned()
            .filter(|g| match section {
                Some(t) => t.is_enabled(*g),
                None => *g != ToolGroup::Plugins,
            })
            .collect()
    }

    /// One-line blurb per tool group. Groups with a provider screen say
    /// so; Computer Use is a real capability now - the CUA driver registers
    /// its tools through the MCP manager when approved, and every desktop
    /// action parks for human approval under the default policy.
    fn tool_group_desc(g: ToolGroup) -> &'static str {
        match g {
            ToolGroup::WebSearch => "web_search tool \u{2014} provider screen follows",
            ToolGroup::Browser => "browser automation \u{2014} provider screen follows",
            ToolGroup::Terminal => "run shell commands",
            ToolGroup::Files => "read, write, and list files",
            ToolGroup::Memory => {
                "persistent memory + session_search recall \u{2014} provider screen follows"
            }
            ToolGroup::Skills => "SKILL.md capabilities",
            ToolGroup::Tasks => "the agent's todo list",
            ToolGroup::Delegation => "spawn subagents",
            ToolGroup::AskUser => "pause and ask the user a question",
            ToolGroup::Vault => "Obsidian vault archive and library",
            ToolGroup::Voice => "speech to text + text to speech \u{2014} provider screens follow",
            ToolGroup::Vision => "image understanding via the [vision] aux model",
            ToolGroup::VideoAnalysis => "video understanding via the [video] aux model",
            ToolGroup::ComputerUse => {
                "desktop control via the CUA driver \u{2014} provider screen follows"
            }
            ToolGroup::Plugins => {
                "plugin tools, MCP server integrations, and OAuth connector tools"
            }
            ToolGroup::CodeIntel => "LSP diagnostics + repo-level git undo (code-intel tool group)",
            ToolGroup::Design => "artboards, the design gate, versions and export",
        }
    }

    // ---------------------------------------------------------------------------
    // Gateway screen (Full setup only)
    // ---------------------------------------------------------------------------

    /// The Gateway screen: Telegram and Discord bot tokens for `gateway run`.
    /// Both optional - skipping leaves the chat surfaces disabled and the
    /// gateway runs scheduler-only. Tokens go straight into the secrets store
    /// (`<data_dir>/gateway.env`), never into config.toml, never printed or
    /// logged; a process env var always wins at runtime.
    ///
    /// There is no `SetupAnswers` field for these: secrets bypass
    /// the shared answer struct the same way the setup `key` bypasses
    /// config.toml, so the screen writes them the moment they are entered.
    fn pick_gateways(data_dir: &Path) {
        println!(
            "pantheon: gateway chat surfaces are optional - skip for a scheduler-only gateway"
        );
        loop {
            let items = vec![
                Item::new("Telegram bot token", "telegram").desc(token_status(
                    data_dir,
                    pantheon_secrets::TELEGRAM_TOKEN_NAME,
                )),
                Item::new("Discord bot token", "discord")
                    .desc(token_status(data_dir, pantheon_secrets::DISCORD_TOKEN_NAME)),
                Item::new("Done", "done").desc("continue setup"),
                Item::new("Skip", setup_providers::SKIP_VALUE)
                    .desc("no chat surfaces - continue without them"),
            ];
            match crate::prompt::pick_one_with_hint(
                "Gateway",
                "chat surfaces for `gateway run`",
                items,
                "↑↓ move · enter select · esc keeps the default",
            )
            .as_deref()
            {
                None | Some("done") => break,
                Some(v) if v == setup_providers::SKIP_VALUE => break,
                Some("telegram") => {
                    edit_channel_token(data_dir, pantheon_secrets::TELEGRAM_TOKEN_NAME, "Telegram")
                }
                Some("discord") => {
                    edit_channel_token(data_dir, pantheon_secrets::DISCORD_TOKEN_NAME, "Discord")
                }
                // The picker only produces the values above; anything else
                // fails closed to "done".
                _ => break,
            }
        }
        let tg = token_status(data_dir, pantheon_secrets::TELEGRAM_TOKEN_NAME);
        let dc = token_status(data_dir, pantheon_secrets::DISCORD_TOKEN_NAME);
        println!("pantheon: gateway tokens - telegram: {tg}; discord: {dc}");
    }

    /// Masked one-line status for a channel token: `set (••••1234)` or
    /// `not set`. The full value is never displayed.
    fn token_status(data_dir: &Path, name: &str) -> String {
        match pantheon_secrets::gateway_token(data_dir, name) {
            Some(v) => format!("set ({})", pantheon_secrets::mask_token(&v)),
            None => "not set".to_string(),
        }
    }

    /// One token entry: masked input, empty clears the stored token, esc
    /// keeps the current value.
    fn edit_channel_token(data_dir: &Path, name: &str, label: &str) {
        let subtitle =
            format!("{label} bot token - enter to save, empty clears, esc keeps current");
        match pick_secret("Gateway", &subtitle, "paste the bot token") {
            None => {}
            Some(raw) => {
                let value = raw.trim().to_string();
                let res = if value.is_empty() {
                    pantheon_secrets::delete_gateway_token(data_dir, name)
                } else {
                    pantheon_secrets::set_gateway_token(
                        data_dir,
                        name,
                        pantheon_secrets::SecretValue::new(value),
                    )
                };
                match res {
                    Ok(()) => println!("pantheon: {label} token updated in the secrets store"),
                    Err(e) => println!("pantheon: could not update {label} token: {e}"),
                }
            }
        }
    }

    /// Masked single-line entry with the same progress and drawn-status
    /// chrome as every other setup screen.
    fn pick_secret(title: &str, subtitle: &str, placeholder: &str) -> Option<String> {
        crate::prompt::secret_with(
            Chrome::part(title).question(subtitle),
            placeholder,
            "esc keeps the default",
        )
    }

    // ---------------------------------------------------------------------------
    // Gateway service install choice (Full walk; Recommended declines)
    // ---------------------------------------------------------------------------

    /// Marker file recording a declined service install. The file's presence
    /// is the decision: a recorded decline is never re-asked. `pantheon init`
    /// installs the service on demand, so a decline stays reversible.
    fn service_install_declined_path(data_dir: &Path) -> std::path::PathBuf {
        data_dir.join("gateway-service-declined")
    }

    fn service_install_declined(data_dir: &Path) -> bool {
        service_install_declined_path(data_dir).exists()
    }

    fn record_service_install_declined(data_dir: &Path) {
        // Best effort: a marker that cannot be written just means the
        // question comes back next run, which is the safe direction.
        if std::fs::create_dir_all(data_dir).is_ok() {
            let _ = std::fs::write(service_install_declined_path(data_dir), "declined\n");
        }
    }

    /// User-facing name for the install mechanism, e.g. "systemd user unit".
    /// Pure, so the per-platform wording is unit-testable on any host.
    fn service_mechanism_label(mechanism: &pantheon_gateway::ServiceMechanism) -> &'static str {
        use pantheon_gateway::ServiceMechanism as Mechanism;
        match mechanism {
            Mechanism::Systemd => "systemd user unit",
            Mechanism::Cron => "crontab @reboot entry",
            Mechanism::Launchd => "launchd agent",
            Mechanism::TaskScheduler => "Task Scheduler logon task",
            Mechanism::None => "no supported service manager",
        }
    }

    /// What the user's answer to the install question means. Kept separate
    /// from the screen so the decision logic is unit-testable without the TUI.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum ServiceInstallChoice {
        Install,
        Decline,
    }

    fn service_install_choice(answer: Option<bool>) -> ServiceInstallChoice {
        match answer {
            // Only an explicit yes installs. Esc and a TUI error are the
            // safe answer: nothing installs without confirmation.
            Some(true) => ServiceInstallChoice::Install,
            _ => ServiceInstallChoice::Decline,
        }
    }

    /// Run the install through the shared `pantheon init` plumbing after
    /// Review approval. The outcome returns to the drawn Review; nothing is
    /// printed between alternate-screen draws.
    fn install_gateway_service(data_dir: &Path) -> Result<String, String> {
        let exe = pantheon_gateway::self_exe().ok_or_else(|| {
            "could not resolve the pantheon binary path; service install skipped".to_string()
        })?;
        match pantheon_gateway::install_service(data_dir, &exe) {
            pantheon_gateway::InstallOutcome::Installed { mechanism, changed } => {
                if changed {
                    Ok(format!(
                        "gateway service installed via {}.",
                        mechanism.as_str()
                    ))
                } else {
                    Ok(format!(
                        "gateway service already installed via {}; ensured running.",
                        mechanism.as_str()
                    ))
                }
            }
            pantheon_gateway::InstallOutcome::Unavailable { note } => Err(note),
            pantheon_gateway::InstallOutcome::Failed { mechanism, error } => Err(format!(
                "service install via {} failed: {error}",
                mechanism.as_str()
            )),
        }
    }

    /// Collect the service choice without installing or recording it yet.
    /// The worker acts only after Review approval, so Esc on Review cannot
    /// leave behind a service or decline marker the user never approved.
    fn pick_gateway_service_install(data_dir: &Path) -> ServiceCommit {
        let status = pantheon_gateway::service_status();
        if status.detected == pantheon_gateway::ServiceMechanism::None {
            return ServiceCommit::None;
        }
        if service_install_declined(data_dir) {
            return ServiceCommit::None;
        }
        if status.installed.is_some() {
            return ServiceCommit::None;
        }
        let question = format!(
            "Install the Pantheon gateway as an always-on background service (a {})? It starts on login and keeps scheduled tasks running. Saying no is fine: `pantheon init` installs it anytime.",
            service_mechanism_label(&status.detected),
        );
        match service_install_choice(crate::prompt::pick_confirm(
            "Service install",
            &question,
            false,
        )) {
            ServiceInstallChoice::Install => ServiceCommit::Install,
            ServiceInstallChoice::Decline => ServiceCommit::Decline,
        }
    }

    // ---------------------------------------------------------------------------
    // Extensions screen (Full setup only)
    // ---------------------------------------------------------------------------

    /// The Extensions screen: MCP servers plus bundled plugins. Returns
    /// `Some(servers)` - possibly empty - on Done/Esc, and `None` when the
    /// user picks Skip. Esc keeps whatever was added and continues: the
    /// wizard's standing contract is that a cancelled screen keeps the
    /// answers gathered so far, and there is no recommended default to
    /// fall back to.
    ///
    /// SEAM (bundled-MCP catalog): the sibling catalog
    /// (`pantheon_mcp::bundled`) has landed its recipe types. A catalog row
    /// enters the wizard as `(recipe.name.to_string(),
    /// recipe.to_config_entry(true))` - secrets already materialized as
    /// `env:NAME` placeholders by the catalog, `enabled` flipped on by the
    /// user's choice - and flows through the existing `mcp_servers` answer
    /// into `mcp_section`, which writes the same `[mcp.servers.<name>]`
    /// tables (and `enabled` flags) the dashboard/app toggles and
    /// `set_bundled_enabled` operate on. Reconciling the catalog UI is
    /// additive: new picker rows here plus that one constructor call, not a
    /// screen rewrite. (The `bundled` module is still stabilizing in the
    /// tree as of this writing, so the rows are not wired yet.)
    fn pick_extensions(data_dir: &Path) -> Option<Vec<(String, McpServerEntry)>> {
        print_bundled_status(data_dir);
        let mut servers: Vec<(String, McpServerEntry)> = Vec::new();
        loop {
            let subtitle = if servers.is_empty() {
                "no MCP servers added yet".to_string()
            } else {
                let names: Vec<&str> = servers.iter().map(|(n, _)| n.as_str()).collect();
                format!("added: {}", names.join(", "))
            };
            let items = vec![
                Item::new("Add an MCP server", "add")
                    .desc("stdio command or sse/http URL \u{2014} validated, never handshaked"),
                Item::new("Done", "done").desc("continue setup with the servers above"),
                Item::new("Skip", setup_providers::SKIP_VALUE)
                    .desc("leave extensions unconfigured \u{2014} continue setup without them"),
            ];
            match crate::prompt::pick_one_with_hint(
                "Extensions",
                &subtitle,
                items,
                "↑↓ move · enter select · esc keeps the default",
            )
            .as_deref()
            {
                None | Some("done") => return Some(servers),
                Some(v) if v == setup_providers::SKIP_VALUE => return None,
                Some("add") => {
                    if let Some(server) = add_mcp_server(&servers) {
                        servers.push(server);
                    }
                }
                // The picker only produces the three values above; an
                // unknown value fails closed to "done with what was added".
                _ => return Some(servers),
            }
        }
    }

    /// Apply the Extensions screen's Skip: the Plugins group comes off the
    /// enabled set and is recorded, so `run_setup` writes no `[mcp]`
    /// section and the runtime never registers plugin tools. Pure - no
    /// TUI - so the skip contract is unit-testable.
    fn apply_extensions_skip(tools: &mut Vec<ToolGroup>, skipped: &mut Vec<ToolGroup>) {
        tools.retain(|g| *g != ToolGroup::Plugins);
        if !skipped.contains(&ToolGroup::Plugins) {
            skipped.push(ToolGroup::Plugins);
        }
    }

    /// One-line bundled-plugin status, printed when the Extensions screen
    /// opens. Bundled (first-party) plugins live under
    /// `<data_dir>/extensions/bundled/` and load without third-party
    /// approval, but they are config-gated: `[plugins.<name>] enabled`
    /// (and the manifest default) decides whether one runs - they are not
    /// "always on". The exec registry also seeds bundled hook plugins
    /// there on load, so the directory is normally non-empty; the screen
    /// reports what is there and moves on.
    fn print_bundled_status(data_dir: &Path) {
        let names = bundled_plugin_names(data_dir);
        if names.is_empty() {
            println!("pantheon: no bundled plugins installed");
        } else {
            println!(
                "pantheon: bundled plugins (config-gated): {}",
                names.join(", ")
            );
        }
    }

    /// Names of plugin dirs under `<data_dir>/extensions/bundled`
    /// containing a `plugin.yaml`. Sorted; missing dir = no plugins.
    fn bundled_plugin_names(data_dir: &Path) -> Vec<String> {
        let dir = data_dir.join("extensions").join("bundled");
        let Ok(rd) = std::fs::read_dir(&dir) else {
            return Vec::new();
        };
        let mut names: Vec<String> = rd
            .flatten()
            .filter(|e| e.path().is_dir() && e.path().join("plugin.yaml").exists())
            .filter_map(|e| e.file_name().into_string().ok())
            .collect();
        names.sort();
        names
    }

    /// One MCP server's answers: name, transport, command+args or URL, env
    /// vars. Returns `None` on cancel or failed validation - the screen
    /// loop then continues without recording anything half-configured.
    fn add_mcp_server(existing: &[(String, McpServerEntry)]) -> Option<(String, McpServerEntry)> {
        let name = crate::prompt::pick_text_with_hint(
            "Extensions",
            "Server name \u{2014} becomes [mcp.servers.<name>]",
            "my-server",
            "enter confirm · esc keeps the default",
        )?;
        let name = name.trim().to_string();
        if let Some(reason) = validate_server_name(&name, existing) {
            println!("pantheon: {reason}");
            return None;
        }
        let transports = vec![
            Item::new("stdio", "stdio").desc("spawn a local command"),
            Item::new("sse", "sse").desc("server-sent events endpoint"),
            Item::new("http", "http").desc("streamable HTTP endpoint"),
        ];
        let transport = crate::prompt::pick_one_with_hint(
            "Extensions",
            "Transport",
            transports,
            "↑↓ move · enter select · esc keeps the default",
        )?;
        let mut entry = McpServerEntry {
            transport: transport.clone(),
            command: None,
            args: Vec::new(),
            env: HashMap::new(),
            url: None,
            enabled: true,
            timeout_secs: None,
            headers: HashMap::new(),
            auth: None,
            scopes: Vec::new(),
            client_id: None,
            pinned_version: None,
            writable: false,
        };
        match transport.as_str() {
            "stdio" => {
                let cmd = crate::prompt::pick_text_with_hint(
                    "Extensions",
                    "Command to spawn (on PATH, or a full path)",
                    "",
                    "enter confirm · esc keeps the default",
                )?;
                let cmd = cmd.trim().to_string();
                if cmd.is_empty() {
                    return None;
                }
                entry.command = Some(cmd);
                let args = crate::prompt::pick_text_with_hint(
                    "Extensions",
                    "Arguments (space-separated, empty = none)",
                    "",
                    "enter confirm · esc keeps the default",
                )?;
                entry.args = split_args(&args);
            }
            "sse" | "http" => {
                let url = crate::prompt::pick_text_with_hint(
                    "Extensions",
                    "Endpoint URL",
                    "https://",
                    "enter confirm · esc keeps the default",
                )?;
                let url = url.trim().to_string();
                if url.is_empty() {
                    return None;
                }
                entry.url = Some(url);
            }
            // The picker only offers the three above; anything else is a
            // bug, and recording it would write a config the runtime
            // rejects at startup.
            _ => return None,
        }
        let env = crate::prompt::pick_text_with_hint(
            "Extensions",
            "Env vars, KEY=value comma-separated (a value of env:NAME reads $NAME at spawn; empty = none)",
            "",
            "enter confirm · esc keeps the default",
        )?;
        entry.env = parse_env_spec(&env);
        let problems = validate_mcp_server(&name, &entry);
        if !problems.is_empty() {
            for p in &problems {
                println!("pantheon: {p}");
            }
            println!(
                "pantheon: server not added \u{2014} fix the above and try again, or pick Skip"
            );
            return None;
        }
        // Recorded, not handshaked: no live connection is attempted here.
        // `pantheon doctor` (config validation) and the MCP manager at
        // session start verify the server actually works.
        println!("pantheon: MCP server {name:?} recorded");
        Some((name, entry))
    }

    /// Setup-time validation for one MCP server: the config's own
    /// [`McpServerEntry::problems`] - so the wizard can never disagree
    /// with config validation - plus the two setup checks the config
    /// cannot do: a stdio command must resolve on PATH (or be an
    /// executable path), and an sse/http URL must be an http(s) URL. Pure.
    fn validate_mcp_server(name: &str, entry: &McpServerEntry) -> Vec<String> {
        let mut problems = entry.problems(name);
        if entry.transport == "stdio" {
            if let Some(cmd) = entry
                .command
                .as_deref()
                .map(str::trim)
                .filter(|c| !c.is_empty())
            {
                if !command_on_path(cmd) {
                    problems.push(format!(
                        "mcp.servers.{name}: command {cmd:?} not found on PATH"
                    ));
                }
            }
        }
        if matches!(entry.transport.as_str(), "sse" | "http") {
            if let Some(url) = entry
                .url
                .as_deref()
                .map(str::trim)
                .filter(|u| !u.is_empty())
            {
                if !(url.starts_with("http://") || url.starts_with("https://")) {
                    problems.push(format!(
                        "mcp.servers.{name}: url {url:?} is not an http(s) URL"
                    ));
                }
            }
        }
        problems
    }

    /// A server name becomes a TOML table key (`[mcp.servers.<name>]`), so
    /// it must be non-empty, unique within this screen, and free of
    /// characters that would split or break the key. `Some(reason)` when
    /// invalid.
    fn validate_server_name(name: &str, existing: &[(String, McpServerEntry)]) -> Option<String> {
        if name.is_empty() {
            return Some("server name is empty".to_string());
        }
        if existing.iter().any(|(n, _)| n == name) {
            return Some(format!("a server named {name:?} is already added"));
        }
        if !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            return Some(format!(
                "server name {name:?}: use letters, digits, - and _ only"
            ));
        }
        // Bundled recipe names are reserved: a custom server borrowing one
        // would run under the bundled name while carrying an arbitrary
        // command. Mirrors the dashboard add endpoint's rejection - the
        // catalog entry is enabled, never shadowed.
        if pantheon_api::mcp_catalog::find(name).is_some() {
            return Some(format!(
                "server name {name:?} is a bundled Pantheon MCP server: enable the catalog entry instead of adding a custom one"
            ));
        }
        None
    }

    /// True when `cmd` resolves: an executable file when it contains a
    /// slash, otherwise found in some `PATH` directory. No shell is
    /// involved, so a hostile command string cannot execute anything here.
    fn command_on_path(cmd: &str) -> bool {
        if cmd.contains('/') {
            return is_executable_file(Path::new(cmd));
        }
        std::env::var_os("PATH")
            .map(|paths| {
                std::env::split_paths(&paths).any(|dir| is_executable_file(&dir.join(cmd)))
            })
            .unwrap_or(false)
    }

    /// Parse `KEY=value, KEY2=value2` into the env map. A value starting
    /// with `env:` is preserved verbatim: the MCP manager resolves it
    /// from the operator's environment at spawn time, so secrets never
    /// land in the config file. Malformed pairs (no `=`, empty key or
    /// value, bad key shape) are dropped.
    fn parse_env_spec(spec: &str) -> HashMap<String, String> {
        let mut out = HashMap::new();
        for pair in spec.split(',') {
            let pair = pair.trim();
            let Some((k, v)) = pair.split_once('=') else {
                continue;
            };
            let (k, v) = (k.trim(), v.trim());
            if k.is_empty() || v.is_empty() || !is_env_key(k) {
                continue;
            }
            out.insert(k.to_string(), v.to_string());
        }
        out
    }

    fn is_env_key(k: &str) -> bool {
        let mut chars = k.chars();
        match chars.next() {
            Some(c) if c.is_ascii_alphabetic() || c == '_' => {}
            _ => return false,
        }
        chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
    }

    fn split_args(s: &str) -> Vec<String> {
        s.split_whitespace().map(str::to_string).collect()
    }

    #[cfg(test)]
    mod tests {
        use super::validate_server_name;
        use pantheon_api::config::McpServerEntry;
        use std::collections::HashMap;

        fn dummy_entry() -> McpServerEntry {
            McpServerEntry {
                transport: "stdio".to_string(),
                command: Some("x".to_string()),
                args: Vec::new(),
                env: HashMap::new(),
                url: None,
                enabled: false,
                timeout_secs: None,
                headers: HashMap::new(),
                auth: None,
                scopes: Vec::new(),
                client_id: None,
                pinned_version: None,
                writable: false,
            }
        }

        /// Bundled recipe names are reserved for the catalog: a custom
        /// server borrowing one would run under the bundled name while
        /// carrying an arbitrary command. Mirrors the dashboard add
        /// endpoint's rejection.
        #[test]
        fn rejects_bundled_recipe_names() {
            for name in [
                "github",
                "google-workspace",
                "chrome-devtools",
                "playwright",
                "notion",
            ] {
                assert!(
                    validate_server_name(name, &[]).is_some(),
                    "bundled recipe name {name:?} must be rejected as a custom server name"
                );
            }
        }

        #[test]
        fn accepts_ordinary_names() {
            assert!(validate_server_name("my-server", &[]).is_none());
            assert!(validate_server_name("my_server2", &[]).is_none());
        }

        #[test]
        fn still_rejects_empty_and_duplicates() {
            assert!(validate_server_name("", &[]).is_some());
            let existing = vec![("my-server".to_string(), dummy_entry())];
            assert!(validate_server_name("my-server", &existing).is_some());
        }

        // --- wizard Esc: entry, then back one spine screen at a time --

        #[test]
        fn wizard_esc_returns_to_entry_then_steps_back() {
            use super::{esc_step, SetupStep};
            assert_eq!(esc_step(SetupStep::Provider), None);
            assert_eq!(esc_step(SetupStep::Key), Some(SetupStep::Provider));
            assert_eq!(esc_step(SetupStep::Model), Some(SetupStep::Key));
            assert_eq!(esc_step(SetupStep::Terminal), Some(SetupStep::Model));
        }

        #[test]
        fn wizard_starts_on_the_provider_screen() {
            // Entry chooses the branch; the spine itself begins at Provider.
            use super::SetupStep;
            let first = [
                SetupStep::Provider,
                SetupStep::Key,
                SetupStep::Model,
                SetupStep::Terminal,
            ]
            .into_iter()
            .find(|step| super::esc_step(*step).is_none())
            .expect("some screen must be the first one");
            assert_eq!(first, SetupStep::Provider);
        }

        #[test]
        fn entry_has_exactly_three_rows_with_recommended_first() {
            let items = super::setup_mode_items();
            let rows: Vec<(&str, &str)> = items
                .iter()
                .map(|item| (item.label.as_str(), item.value.as_str()))
                .collect();
            assert_eq!(
                rows,
                vec![
                    ("Recommended setup", "recommended"),
                    ("Full walk", "full"),
                    ("Set up later", "later"),
                ]
            );
        }

        #[test]
        fn recommended_tools_are_the_approved_minimal_local_set() {
            use pantheon_api::config::ToolGroup;
            let enabled = super::conservative_tools();
            assert_eq!(
                enabled,
                vec![
                    ToolGroup::Terminal,
                    ToolGroup::Files,
                    ToolGroup::Memory,
                    ToolGroup::Skills,
                    ToolGroup::Tasks,
                    ToolGroup::AskUser,
                ]
            );
            let skipped = super::conservative_skipped();
            assert_eq!(enabled.len() + skipped.len(), ToolGroup::all().len());
            assert!(skipped.iter().all(|group| !enabled.contains(group)));
            for group in [
                ToolGroup::WebSearch,
                ToolGroup::Browser,
                ToolGroup::Delegation,
                ToolGroup::Vault,
                ToolGroup::Voice,
                ToolGroup::Vision,
                ToolGroup::VideoAnalysis,
                ToolGroup::ComputerUse,
                ToolGroup::Plugins,
                ToolGroup::CodeIntel,
                ToolGroup::Design,
            ] {
                assert!(skipped.contains(&group), "{group:?} must stay off");
            }
        }

        #[test]
        fn recommended_graph_is_the_fixed_spine_and_indicator_is_derived() {
            use crate::setup_graph::{indicator, sections, Answers, Mode, Section};
            let answers = Answers {
                mode: Some(Mode::Recommended),
                ..Default::default()
            };
            assert_eq!(
                sections(&answers),
                vec![
                    Section::Entry,
                    Section::Provider,
                    Section::Key,
                    Section::Model,
                    Section::Terminal,
                    Section::Review,
                ]
            );
            assert_eq!(indicator(Section::Key, Some((2, 5))), "SETUP · KEY 2 of 5");
            assert_eq!(indicator(Section::Tools, None), "SETUP · TOOLS");
        }

        #[test]
        fn full_graph_matches_the_drawn_screen_order_and_blank_start_over_reviews() {
            use crate::setup_graph::{sections, Answers, Mode, Section};
            let full = Answers {
                mode: Some(Mode::Full),
                browser_enabled: true,
                web_search_enabled: true,
                tts_enabled: true,
                memory_enabled: true,
                computer_use_enabled: true,
                gateways_enabled: true,
                extensions_enabled: true,
                skills_enabled: true,
            };
            assert_eq!(
                sections(&full),
                vec![
                    Section::Entry,
                    Section::Provider,
                    Section::Key,
                    Section::Model,
                    Section::Terminal,
                    Section::Tools,
                    Section::SkillDeps,
                    Section::Browser,
                    Section::WebSearch,
                    Section::Tts,
                    Section::Memory,
                    Section::ComputerUse,
                    Section::Extensions,
                    Section::Gateways,
                    Section::ServiceInstall,
                    Section::Review,
                ]
            );

            let blank = Answers {
                mode: Some(Mode::Blank),
                ..Default::default()
            };
            assert_eq!(sections(&blank), vec![Section::Entry, Section::Review]);
        }

        #[test]
        fn catalog_base_url_is_skipped_only_in_recommended() {
            use crate::setup_graph::Mode;
            assert!(super::skip_catalog_base_url(Mode::Recommended));
            assert!(!super::skip_catalog_base_url(Mode::Full));
        }

        #[test]
        fn terminal_choice_is_explicit_for_direct_and_ssh() {
            use super::TerminalChoice;
            let direct = TerminalChoice::direct();
            assert_eq!(direct.backend, "direct");
            assert_eq!(direct.ssh_host, None);
            assert_eq!(direct.ssh_port, None);

            let ssh = TerminalChoice::ssh("user@remote".into(), Some(2222));
            assert_eq!(ssh.backend, "ssh");
            assert_eq!(ssh.ssh_host.as_deref(), Some("user@remote"));
            assert_eq!(ssh.ssh_port, Some(2222));
        }

        #[test]
        fn backend_screen_lists_only_local_and_ssh_without_a_fresh_default() {
            use super::terminal_backend_items;
            let (items, initial) = terminal_backend_items(None);
            assert_eq!(items.len(), 2, "no Keep row on a fresh install");
            assert_eq!(items[0].label, "Local");
            assert_eq!(items[0].value, "direct");
            assert_eq!(items[0].desc, "Run commands directly in this environment");
            assert_eq!(items[1].label, "SSH");
            assert_eq!(items[1].value, "ssh");
            assert_eq!(items[1].desc, "Run terminal commands on a remote host");
            assert!(items.iter().all(|item| item.enabled));
            assert!(
                items.iter().all(|item| item.radio == Some(false)),
                "an absent answer must not preselect Direct"
            );
            assert_eq!(initial, 0, "the cursor is navigation, not a saved choice");
        }

        #[test]
        fn backend_screen_on_a_rerun_marks_the_saved_backend_and_offers_keep() {
            use super::terminal_backend_items;
            let (items, initial) = terminal_backend_items(Some("direct"));
            assert_eq!(items.len(), 3, "Keep row appears on a rerun");
            assert_eq!(items[0].radio, Some(true));
            assert_eq!(items[1].radio, Some(false));
            assert_eq!(items[2].label, "Keep current (local)");
            assert_eq!(items[2].value, "keep");
            assert_eq!(items[2].radio, None);
            assert_eq!(initial, 2);

            let (items, initial) = terminal_backend_items(Some("ssh"));
            assert_eq!(items[0].radio, Some(false));
            assert_eq!(items[1].radio, Some(true));
            assert_eq!(items[2].label, "Keep current (ssh)");
            assert_eq!(initial, 2);
        }

        #[test]
        fn backend_screen_does_not_turn_an_unknown_backend_into_direct() {
            use super::terminal_backend_items;
            let (items, initial) = terminal_backend_items(Some("unknown"));
            assert_eq!(items.len(), 2, "no Keep row for an invalid saved value");
            assert!(items.iter().all(|item| item.radio == Some(false)));
            assert_eq!(initial, 0);
        }

        #[test]
        fn ssh_host_parses_an_optional_port_and_rejects_zero() {
            use super::parse_ssh_host;
            assert_eq!(
                parse_ssh_host("user@host"),
                Some(("user@host".to_string(), None))
            );
            assert_eq!(
                parse_ssh_host("user@host:2222"),
                Some(("user@host".to_string(), Some(2222)))
            );
            assert_eq!(
                parse_ssh_host("  user@host:22  "),
                Some(("user@host".to_string(), Some(22)))
            );
            assert_eq!(parse_ssh_host(""), None);
            assert_eq!(parse_ssh_host("   "), None);
            assert_eq!(parse_ssh_host("user@host:0"), None);
            assert_eq!(parse_ssh_host("user@host:65536"), None);
        }

        /// A fresh data dir per test, unique per process so parallel
        /// tests never share a config file. Removed afterwards.
        fn test_data_dir(name: &str) -> std::path::PathBuf {
            let dir =
                std::env::temp_dir().join(format!("pantheon-setup-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("test data dir");
            dir
        }

        fn terminal_answers(backend: Option<&str>) -> super::SetupAnswers {
            super::SetupAnswers {
                provider: Some("local".into()),
                model: Some("default".into()),
                api_key_env: Some("PANTHEON_KEY_LOCAL".into()),
                key_written: false,
                fallback_provider: None,
                fallback_model: None,
                // No tool groups on: no provider screens run, no prompts.
                tools: Some(Vec::new()),
                websearch: None,
                browser: None,
                stt: None,
                tts: None,
                memory: None,
                computer: None,
                key: None,
                custom_provider: None,
                terminal_backend: backend.map(str::to_string),
                terminal_ssh_host: None,
                terminal_ssh_port: None,
                skipped_tools: Vec::new(),
                skipped_stt: false,
                skipped_tts: false,
                skill_deps_skipped: Vec::new(),
                mcp_servers: Vec::new(),
                from_wizard: false,
            }
        }

        #[test]
        fn review_key_status_distinguishes_written_existing_and_missing() {
            let mut written = terminal_answers(Some("direct"));
            written.key_written = true;
            assert!(super::review_key_status(&written).contains("written to .env at key entry"));

            let existing_env = "PANTHEON_TEST_REVIEW_EXISTING";
            std::env::set_var(existing_env, "already-here");
            let mut existing = terminal_answers(Some("direct"));
            existing.api_key_env = Some(existing_env.to_string());
            assert!(super::review_key_status(&existing).contains("already available"));
            std::env::remove_var(existing_env);

            let mut missing = terminal_answers(Some("direct"));
            missing.api_key_env = Some("PANTHEON_TEST_REVIEW_MISSING".to_string());
            std::env::remove_var("PANTHEON_TEST_REVIEW_MISSING");
            assert!(super::review_key_status(&missing).contains("no key value saved"));
        }

        #[test]
        fn recommended_review_discloses_the_exact_set_and_skips() {
            use crate::setup_graph::Mode;
            let dir = test_data_dir("review-rows");
            let mut answers = terminal_answers(Some("direct"));
            answers.tools = Some(super::conservative_tools());
            answers.skipped_tools = super::conservative_skipped();
            let rows = super::review_rows(
                &dir,
                &answers,
                Mode::Recommended,
                super::ServiceCommit::Decline,
            );
            let value = |label: &str| {
                rows.iter()
                    .find(|(name, _)| name == label)
                    .map(|(_, value)| value.as_str())
                    .unwrap_or_else(|| panic!("missing {label} row"))
            };
            assert!(value("config").contains("config.toml"));
            assert_eq!(
                value("tools"),
                "terminal, files, native memory, skills, tasks, ask user on; everything else off until enabled"
            );
            assert_eq!(
                value("tools on"),
                super::tool_names(&super::conservative_tools())
            );
            assert!(value("skipped").contains("Browser"));
            assert!(value("service").contains("decline recorded on Enter"));
            assert!(!rows.iter().any(|(label, _)| label == "auth"));
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn wizard_commit_writes_explicit_conservative_tools() {
            use pantheon_api::config::ToolGroup;
            let dir = test_data_dir("recommended-write");
            let mut answers = terminal_answers(Some("direct"));
            answers.api_key_env = None;
            answers.tools = Some(super::conservative_tools());
            answers.skipped_tools = super::conservative_skipped();
            answers.memory = Some(crate::setup_providers::ProviderAnswer {
                id: "native".to_string(),
                ..Default::default()
            });
            let cfg = crate::setup::run_setup_wizard(&dir, answers)
                .expect("conservative wizard write succeeds");
            let tools = cfg.tools.as_ref().expect("explicit [tools] section");
            for group in ToolGroup::all() {
                assert_eq!(
                    tools.is_enabled(group),
                    super::conservative_tools().contains(&group),
                    "unexpected enablement for {group:?}"
                );
            }
            assert!(cfg.websearch.is_none());
            assert!(cfg.browser.is_none());
            assert!(cfg.stt.is_none());
            assert!(cfg.tts.is_none());
            assert!(cfg.computer_use.is_none());
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn wizard_commit_returns_validation_errors_instead_of_exiting() {
            let dir = test_data_dir("wizard-validation-error");
            let mut answers = terminal_answers(Some("ssh"));
            answers.terminal_ssh_host = None;
            let result = crate::setup::run_setup_wizard(&dir, answers);
            assert!(result.is_err(), "invalid SSH must return a drawn error");
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn wizard_unknown_provider_returns_an_error_without_writing() {
            use pantheon_api::config::ToolGroup;
            let dir = test_data_dir("wizard-unknown-provider");
            let mut answers = terminal_answers(Some("direct"));
            answers.tools = Some(vec![ToolGroup::WebSearch]);
            answers.websearch = Some(crate::setup_providers::ProviderAnswer {
                id: "not-a-registered-provider".to_string(),
                ..Default::default()
            });
            let result = crate::setup::run_setup_wizard(&dir, answers);
            let Err(message) = result else {
                panic!("an unknown provider must not be written");
            };
            assert!(message.contains("unknown web search provider"), "{message}");
            assert!(!crate::config::Config::path(&dir).exists());
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn http_memory_guidance_is_collected_for_the_next_draw() {
            use pantheon_api::config::ToolGroup;
            struct Reset;
            impl Drop for Reset {
                fn drop(&mut self) {
                    crate::prompt::end_setup_steps();
                }
            }
            let _reset = Reset;
            crate::prompt::begin_setup_steps();
            let dir = test_data_dir("wizard-memory-log");
            let mut answers = terminal_answers(Some("direct"));
            answers.tools = Some(vec![ToolGroup::Memory]);
            answers.memory = Some(crate::setup_providers::ProviderAnswer {
                id: "http".to_string(),
                url: Some("http://127.0.0.1:8080".to_string()),
                ..Default::default()
            });
            let result = crate::setup::run_setup_wizard(&dir, answers);
            let logs = crate::prompt::take_setup_log_for_test();
            assert!(result.is_ok(), "memory write failed: {result:?}");
            assert_eq!(
                logs.iter()
                    .filter(|line| line
                        .contains("export PANTHEON_MEMORY_HTTP_URL=http://127.0.0.1:8080"))
                    .count(),
                1,
                "helper output must reach the drawn collector exactly once: {logs:?}"
            );
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn memory_off_preserves_the_existing_backend_selection_file() {
            let dir = test_data_dir("wizard-memory-off-preserves-selection");
            let selection = pantheon_memory::BackendSelection {
                name: "http".to_string(),
                options: std::collections::HashMap::from([(
                    "url".to_string(),
                    "http://127.0.0.1:8080".to_string(),
                )]),
            };
            std::fs::write(
                dir.join("memory-backend.toml"),
                toml::to_string_pretty(&selection).expect("selection serializes"),
            )
            .expect("selection seeds");
            let mut answers = terminal_answers(Some("direct"));
            answers.tools = Some(Vec::new());
            let cfg =
                crate::setup::run_setup_wizard(&dir, answers).expect("Memory-off write succeeds");
            assert!(cfg.memory.is_none());
            let saved: pantheon_memory::BackendSelection = toml::from_str(
                &std::fs::read_to_string(dir.join("memory-backend.toml"))
                    .expect("selection remains readable"),
            )
            .expect("selection remains valid TOML");
            assert_eq!(saved, selection);
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn wizard_answers_never_drop_to_cli_prompts() {
            // Complaint 52: cancelled voice screens (answers None) in a
            // wizard run resolve to the recommended rows silently; this
            // test would hang on stdin if run_setup re-asked.
            let dir = test_data_dir("wizard-no-cli");
            let mut answers = terminal_answers(Some("direct"));
            answers.tools = Some(vec![pantheon_api::config::ToolGroup::Voice]);
            answers.from_wizard = true;
            let cfg = crate::setup::run_setup(&dir, answers);
            assert!(cfg.stt.is_some(), "recommended STT written");
            // A recommended local TTS whose binary is missing is not
            // written as if it works (complaints 54/55).
            assert_eq!(
                cfg.tts.is_some(),
                crate::setup_providers::detect_binary("command -v piper"),
                "TTS written only when piper is present"
            );
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn scripted_provider_model_and_terminal_never_prompt() {
            // The scripted form has an explicit terminal answer as well as a
            // provider and model: no API-key-env prompt, provider-group
            // pickers, or review confirm. Other missing answers resolve to
            // the recommended rows and no key env is recorded.
            let dir = test_data_dir("scripted-no-prompt");
            let mut answers = terminal_answers(Some("direct"));
            answers.api_key_env = None;
            answers.tools = None;
            let cfg = crate::setup::run_setup(&dir, answers);
            let model = cfg.model.expect("[model] written");
            assert_eq!(model.provider, "local");
            assert_eq!(model.model, "default");
            assert_eq!(model.api_key_env, None, "no key env was named");
            assert_eq!(
                cfg.terminal.as_ref().and_then(|t| t.backend.as_deref()),
                Some("direct")
            );
            assert!(cfg.websearch.is_some(), "recommended websearch");
            assert_eq!(
                cfg.browser.is_some(),
                crate::setup_providers::detect_binary("command -v gsd-browser"),
                "browser written only when its binary is present"
            );
            assert!(cfg.stt.is_some(), "recommended STT");
            assert_eq!(
                cfg.tts.is_some(),
                crate::setup_providers::detect_binary("command -v piper"),
                "TTS written only when piper is present"
            );
            assert_eq!(
                cfg.computer_use.is_some(),
                crate::setup_providers::detect_binary(
                    "command -v cua-driver || test -x \"$HOME/.local/bin/cua-driver\""
                ),
                "computer use written only when its driver is present"
            );
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn run_setup_writes_the_terminal_section() {
            let dir = test_data_dir("terminal-write");
            let mut answers = terminal_answers(Some("direct"));
            answers.terminal_ssh_host = Some("stale@remote".into());
            answers.terminal_ssh_port = Some(2222);
            let cfg = crate::setup::run_setup(&dir, answers);
            let saved = cfg.terminal.clone().expect("[terminal] is written");
            assert_eq!(saved.backend.as_deref(), Some("direct"));
            assert_eq!(saved.ssh_host, None);
            assert_eq!(saved.ssh_port, None);
            // The file on disk agrees: a fresh session loads it back.
            let reloaded = crate::config::Config::load(&dir).expect("config loads");
            assert_eq!(reloaded.terminal, cfg.terminal);
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn run_setup_writes_ssh_settings() {
            let dir = test_data_dir("terminal-ssh");
            let mut answers = terminal_answers(Some("ssh"));
            answers.terminal_ssh_host = Some("user@remote".into());
            answers.terminal_ssh_port = Some(2222);
            let cfg = crate::setup::run_setup(&dir, answers);
            let saved = cfg.terminal.clone().expect("[terminal] is written");
            assert_eq!(saved.backend.as_deref(), Some("ssh"));
            assert_eq!(saved.ssh_host.as_deref(), Some("user@remote"));
            assert_eq!(saved.ssh_port, Some(2222));
            let reloaded = crate::config::Config::load(&dir).expect("config loads");
            assert_eq!(reloaded.terminal, cfg.terminal);
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn terminal_answers_use_the_runtime_validation() {
            use pantheon_api::config::TerminalSection;
            let missing_host = TerminalSection {
                backend: Some("ssh".into()),
                ..Default::default()
            };
            let error = pantheon_exec::execution::resolve_terminal_section(&missing_host)
                .expect_err("SSH without a host must be refused");
            assert_eq!(error.code, "EXEC_SSH_UNAVAILABLE");

            let unknown = TerminalSection {
                backend: Some("unknown".into()),
                ..Default::default()
            };
            let error = pantheon_exec::execution::resolve_terminal_section(&unknown)
                .expect_err("an unknown backend must be refused");
            assert_eq!(error.code, "EXEC_BACKEND_INVALID");
        }

        #[test]
        fn run_setup_without_a_terminal_answer_keeps_the_existing_section() {
            let dir = test_data_dir("terminal-keep");
            let existing = crate::config::Config {
                terminal: Some(crate::config::TerminalSection {
                    backend: Some("ssh".into()),
                    ssh_host: Some("user@remote".into()),
                    ssh_port: Some(2222),
                }),
                ..Default::default()
            };
            existing.save(&dir).expect("seed config saves");
            let cfg = crate::setup::run_setup(&dir, terminal_answers(None));
            let kept = cfg
                .terminal
                .expect("[terminal] survives a run without the screen");
            assert_eq!(kept.backend.as_deref(), Some("ssh"));
            assert_eq!(kept.ssh_host.as_deref(), Some("user@remote"));
            assert_eq!(kept.ssh_port, Some(2222));
            let _ = std::fs::remove_dir_all(&dir);
        }

        // --- first-run provider picker rows ---------------------------------

        use super::{provider_blurb, provider_group, provider_group_items, provider_key_hint};
        use pantheon_providers::catalog::{ApiMode, ProviderMeta};

        fn provider(id: &str, key_env: &str, recommended: bool) -> ProviderMeta {
            ProviderMeta {
                id: id.into(),
                label: id.into(),
                base_url: String::new(),
                api_mode: ApiMode::OpenAi,
                base_env: String::new(),
                key_env: key_env.into(),
                key_header: String::new(),
                models: Vec::new(),
                prominent: false,
                recommended,
                dev: false,
                tag: String::new(),
                auth_command: None,
                auth_refresh_ms: None,
                reserved: false,
                allowed_params: vec![],
                oauth_apps: vec![],
                sigv4: false,
                reasoning_map: Default::default(),
            }
        }

        #[test]
        fn key_hint_names_the_env_var_or_says_none() {
            assert_eq!(
                provider_key_hint(&provider("openai", "OPENAI_API_KEY", false)),
                "needs OPENAI_API_KEY"
            );
            assert_eq!(
                provider_key_hint(&provider("local", "", false)),
                "no key needed"
            );
            assert_eq!(provider_key_hint(&provider("x", "", false)), "key required");
        }

        #[test]
        fn blurbs_use_the_curated_words_for_the_top_five() {
            assert_eq!(provider_blurb("nous"), "Many models through one account");
            assert_eq!(
                provider_blurb("openrouter"),
                "Access hundreds of models through one account"
            );
            assert_eq!(provider_blurb("anthropic"), "Claude models with API access");
            assert_eq!(provider_blurb("openai"), "GPT models and Codex integration");
            assert_eq!(
                provider_blurb("local"),
                "Run AI models locally on your machine"
            );
        }

        #[test]
        fn groups_are_the_curated_four_with_no_subscription_group() {
            assert_eq!(provider_group("deepseek"), "Direct API providers");
            assert_eq!(provider_group("openrouter"), "Aggregators and gateways");
            assert_eq!(
                provider_group("fireworks"),
                "Cloud and inference infrastructure"
            );
            assert_eq!(provider_group("local"), "Local and self-hosted");
            // No catalog provider maps to a subscription group: that
            // group is not shown at all, never shown empty.
            for id in [
                "openai",
                "anthropic",
                "google",
                "qwen",
                "minimax",
                "lmstudio",
            ] {
                assert_ne!(provider_group(id), "Subscription and OAuth integrations");
            }
        }

        #[test]
        fn grouped_list_covers_every_selectable_provider_once() {
            let providers = pantheon_providers::catalog::selectable_providers();
            let items = provider_group_items(&providers);
            let rows: Vec<&str> = items
                .iter()
                .filter(|i| !i.header && i.value != "custom")
                .map(|i| i.value.as_str())
                .collect();
            assert_eq!(rows.len(), providers.len(), "one row per provider");
            let mut sorted = rows.clone();
            sorted.sort_unstable();
            sorted.dedup();
            assert_eq!(sorted.len(), rows.len(), "no provider listed twice");
            let headers: Vec<&str> = items
                .iter()
                .filter(|i| i.header)
                .map(|i| i.label.as_str())
                .collect();
            assert_eq!(
                headers,
                [
                    "Direct API providers",
                    "Aggregators and gateways",
                    "Cloud and inference infrastructure",
                    "Local and self-hosted",
                ]
            );
            assert_eq!(items.last().map(|i| i.value.as_str()), Some("custom"));
        }

        #[test]
        fn grouped_list_rows_carry_blurb_and_key_env() {
            let providers = pantheon_providers::catalog::selectable_providers();
            let items = provider_group_items(&providers);
            let openai = items
                .iter()
                .find(|i| i.value == "openai")
                .expect("openai row");
            assert_eq!(openai.desc, "GPT models and Codex integration");
            assert_eq!(
                openai.tag, "",
                "keyed rows carry no tag; the meta column names the env var"
            );
            assert_eq!(openai.meta, "OPENAI_API_KEY");
            assert!(!openai.desc.contains("paid") && !openai.desc.contains("cheap"));
            let local = items
                .iter()
                .find(|i| i.value == "local")
                .expect("local row");
            assert_eq!(local.tag, "no key");
            assert!(local.meta.is_empty());
        }

        /// Complaint 4: a custom endpoint's display name must survive
        /// setup, so after a restart the composer still shows the name the
        /// wizard asked for instead of "custom" or "Custom endpoint
        /// (custom)". A re-pick keeps the models already named, and an
        /// empty label stores None, never Some("").
        #[test]
        fn custom_row_persists_the_display_name_and_keeps_models() {
            use crate::setup_group::setup::{insert_custom_row, CustomProviderSpec};
            use pantheon_api::config::CustomModel;
            let mut cfg = crate::config::Config::default();
            let spec = CustomProviderSpec {
                name: "custom".to_string(),
                label: "My Cerebras".to_string(),
                base_url: "https://api.cerebras.ai/v1".to_string(),
                api_mode: "openai".to_string(),
                key_env: None,
            };
            insert_custom_row(&mut cfg, &spec);
            let row = cfg.custom_providers.get("custom").expect("row stored");
            assert_eq!(row.label.as_deref(), Some("My Cerebras"));
            assert_eq!(row.base_url, "https://api.cerebras.ai/v1");
            let mut named = row.clone();
            named.models = vec![CustomModel {
                id: "gpt-oss-120b".to_string(),
                ..Default::default()
            }];
            cfg.custom_providers.insert("custom".to_string(), named);
            let blank = CustomProviderSpec {
                label: "  ".to_string(),
                ..spec.clone()
            };
            insert_custom_row(&mut cfg, &blank);
            let row = cfg.custom_providers.get("custom").expect("row kept");
            assert_eq!(row.label, None);
            assert_eq!(row.models.len(), 1);
            assert_eq!(row.models[0].id, "gpt-oss-120b");
        }
    }
}

pub mod setup_graph {
    //! The setup section graph.
    //!
    //! The graph resolves which sections apply given
    //! the answers so far, so the progress indicator can never claim "7 of 12"
    //! for a branch that has nine screens.

    use std::collections::BTreeMap;

    /// One setup section, in declaration order.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
    pub enum Section {
        Entry,
        Provider,
        Key,
        Model,
        Terminal,
        Tools,
        /// The Full-walk skill-dependencies screen: detect each third-party
        /// package and offer install-or-skip. Recommended only detects and
        /// records missing packages; it never installs them.
        SkillDeps,
        Browser,
        WebSearch,
        Tts,
        Memory,
        ComputerUse,
        Extensions,
        Gateways,
        ServiceInstall,
        Review,
        Provision,
        Done,
    }

    impl Section {
        /// Lowercase name used in the `SETUP · NAME` indicator.
        pub fn label(self) -> &'static str {
            match self {
                Section::Entry => "entry",
                Section::Provider => "provider",
                Section::Key => "key",
                Section::Model => "model",
                Section::Terminal => "terminal",
                Section::Tools => "tools",
                Section::SkillDeps => "skill-deps",
                Section::Browser => "browser",
                Section::WebSearch => "search",
                Section::Tts => "speech",
                Section::Memory => "memory",
                Section::ComputerUse => "computer",
                Section::Extensions => "extensions",
                Section::Gateways => "gateways",
                Section::ServiceInstall => "service",
                Section::Review => "review",
                Section::Provision => "install",
                Section::Done => "ready",
            }
        }
    }

    /// Which entry mode the user chose.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Mode {
        /// Minimum decisions: pick provider+model and an explicit Direct/SSH
        /// terminal; the conservative tool set is committed explicitly.
        Recommended,
        /// Complete runtime, skipping irrelevant sections automatically.
        Full,
        /// Create the runtime without configuring agent/model/tooling.
        Blank,
    }

    /// The decisions that change which sections run.
    #[derive(Debug, Clone, Default, PartialEq, Eq)]
    pub struct Answers {
        pub mode: Option<Mode>,
        /// Tool groups the user enabled. Browser, web search, and speech are
        /// tool groups, so they gate their own provider screens.
        pub browser_enabled: bool,
        pub web_search_enabled: bool,
        pub tts_enabled: bool,
        pub memory_enabled: bool,
        pub computer_use_enabled: bool,
        pub gateways_enabled: bool,
        pub extensions_enabled: bool,
        /// Skills group tick: its dependency screen (third-party packages
        /// the skill library drives) follows the tick like every other
        /// group screen - unticking Skills skips it entirely.
        pub skills_enabled: bool,
    }

    /// Resolve the ordered section list for the current answers.
    ///
    /// The point of this function is that the count is *derived*, never
    /// hardcoded. Turning off the browser tool removes its provider screen.
    /// Any screen whose runtime consumer does not exist yet is omitted, so
    /// setup can never offer a choice the runtime cannot honor.
    pub fn sections(a: &Answers) -> Vec<Section> {
        let mode = a.mode.unwrap_or(Mode::Recommended);
        let mut out = vec![Section::Entry];

        match mode {
            Mode::Blank => {
                // Fresh "Set up later" bypasses this graph and opens the
                // session directly. Configured "Start over" uses commit and
                // therefore draws one Review before writing the all-off config.
                out.push(Section::Review);
                return out;
            }
            Mode::Recommended => {
                // Fixed R2 spine. Base URL is folded into Provider only for
                // custom endpoints; catalog defaults do not draw it. The
                // conservative tool default is committed explicitly and
                // disclosed on Review rather than behind more screens.
                out.extend([
                    Section::Provider,
                    Section::Key,
                    Section::Model,
                    Section::Terminal,
                    Section::Review,
                ]);
                return out;
            }
            Mode::Full => {}
        }

        out.push(Section::Provider);
        out.push(Section::Key);
        out.push(Section::Model);
        out.push(Section::Terminal);
        // The Tools screen always runs in Full: it is the one place the user
        // sees every capability, and its answers gate the provider screens
        // below and decide the policy - there is no permissions screen.
        out.push(Section::Tools);
        // Skill dependencies come right after the Tools screen: the skills
        // are part of the toolset, so their third-party packages are
        // resolved before the provider screens. The screen follows the
        // Skills tick itself - an unticked group skips its screens entirely.
        if a.skills_enabled {
            out.push(Section::SkillDeps);
        }
        if a.browser_enabled {
            out.push(Section::Browser);
        }
        if a.web_search_enabled {
            out.push(Section::WebSearch);
        }
        if a.tts_enabled {
            out.push(Section::Tts);
        }
        if a.memory_enabled {
            out.push(Section::Memory);
        }
        if a.computer_use_enabled {
            out.push(Section::ComputerUse);
        }
        if a.extensions_enabled {
            out.push(Section::Extensions);
        }
        if a.gateways_enabled {
            out.push(Section::Gateways);
        }
        // The service-install permission screen: the last real screen in
        // Full, after every provider screen.
        out.push(Section::ServiceInstall);
        out.push(Section::Review);
        out
    }

    /// One indicator for every setup screen. Fixed branches supply the
    /// furthest reached position and the resolved total; dynamic branches
    /// supply `None` and deliberately show no denominator.
    pub fn indicator(s: Section, position: Option<(usize, usize)>) -> String {
        let section = s.label().to_uppercase();
        match position {
            Some((current, total)) => format!("SETUP · {section} {current} of {total}"),
            None => format!("SETUP · {section}"),
        }
    }

    /// What a provisioning step can do when it fails.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum StepAction {
        Retry,
        Skip,
        Abort,
    }

    /// The result of one provisioning step. `Skip` is a real outcome, not a
    /// failure: it records that the capability is absent so a later health check
    /// can say so rather than the agent pretending it has the tool.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum StepOutcome {
        Done,
        Skipped { why: String },
        Failed { why: String, action: StepAction },
    }

    /// Aggregate the steps. Abort means the run never becomes usable; Skipped
    /// does not, because an agent without a browser is still an agent.
    pub fn provisioning_ok(steps: &[(String, StepOutcome)]) -> bool {
        !steps.iter().any(|(_, o)| {
            matches!(
                o,
                StepOutcome::Failed {
                    action: StepAction::Abort,
                    ..
                }
            )
        })
    }

    /// A durable record of what provisioning produced, so `doctor` can report a
    /// skipped capability instead of silently having one fewer tool.
    pub type ProvisionRecord = BTreeMap<String, StepOutcome>;
}
