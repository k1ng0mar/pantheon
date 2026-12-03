//! Behavioral evals for the Design Studio subsystem.
//!
//! Covers: the tool group gates the `design_*` tools (off = none
//! registered), the group grants only the two filesystem capabilities, a
//! static gate run reports what is wrong and records it, and the exports
//! that need a rendered page refuse with a reason instead of shipping
//! something that looks like the design.
//!
//! Run with `cargo test -p pantheon-eval`.

use pantheon_api::capability::Capability;
use pantheon_api::config::{ToolGroup, ToolsSection};
use pantheon_design::gate_group::{self, AuditRequest, Severity};
use pantheon_design::tools_group::DesignOptions;
use pantheon_design::{export_group, systems_group, types_group};
use std::collections::BTreeMap;

fn page() -> String {
    "<!doctype html><html lang=\"en\"><head><meta name=\"viewport\" content=\"width=device-width\">\
<title>A clinic in Leeds</title>\
<script type=\"application/json\" id=\"dh-knobs\">{\"knobs\":[{\"var\":\"--hero\",\"label\":\"Hero spacing\",\"type\":\"range\",\"min\":24,\"max\":160,\"step\":4,\"unit\":\"px\",\"default\":96}]}</script>\
<style>:root{--ground:#faf9f6;--ink:#16150f;--hero:96px}\
body{background:var(--ground);color:var(--ink)}\
h1{font-size:48px;padding:var(--hero) 0}p{font-size:18px;line-height:1.6}</style>\
</head><body><h1>A clinic in Leeds</h1><p>Book a nurse visit.</p></body></html>"
        .to_string()
}

fn temp_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "pantheon-eval-design-{name}-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir.canonicalize().unwrap()
}

#[test]
fn the_tool_group_is_a_new_group_and_reads_as_one() {
    assert_eq!(ToolGroup::parse("design"), Some(ToolGroup::Design));
    assert_eq!(ToolGroup::Design.key(), "design");
    assert!(ToolGroup::all().contains(&ToolGroup::Design));
    assert_eq!(ToolGroup::all().len(), 17);
    // Absent means on, like every other group.
    assert!(ToolsSection::default().is_enabled(ToolGroup::Design));
    let section = ToolsSection {
        design: Some(false),
        ..Default::default()
    };
    assert!(!section.is_enabled(ToolGroup::Design));
    // A setup answer that leaves everything on writes no section at all.
    assert!(ToolsSection::from_enabled(&ToolGroup::all()).is_none());
    let only_files = ToolsSection::from_enabled(&[ToolGroup::Files])
        .expect("a partial selection must be written");
    assert!(!only_files.is_enabled(ToolGroup::Design));
}

#[test]
fn no_design_tool_asks_for_browser_or_network() {
    // The group is the permission story: every design tool rides one of the
    // two filesystem capabilities, so enabling it never widens a run to the
    // browser or to the network.
    for (schema, capability) in pantheon_design::tools_group::tools() {
        assert!(
            matches!(
                capability,
                Capability::FilesystemRead | Capability::FilesystemWrite
            ),
            "{} must ride a filesystem capability, got {capability:?}",
            schema.name
        );
    }
}

#[test]
fn the_design_tools_register_behind_their_group() {
    let dir = temp_dir("register");
    let mut reg = pantheon_tools::tools::ToolRegistry::new();
    pantheon_tools::design_tools::register_default(&mut reg, dir.clone(), dir.clone());
    let names = reg.names();
    for expected in [
        "design_list",
        "design_write",
        "design_gate",
        "design_critique",
        "design_export",
    ] {
        assert!(
            names.iter().any(|name| name == expected),
            "{expected} must register: {names:?}"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_static_gate_run_names_what_is_wrong_and_passes_a_sound_page() {
    let sound = gate_group::audit(&AuditRequest {
        html: &page(),
        artifact_type: types_group::by_id("website"),
        system: None,
        deliberate: &[],
        render: None,
    });
    assert_eq!(sound.verdict, "pass");
    let sound_rules: Vec<&str> = sound.findings.iter().map(|f| f.rule).collect();
    assert!(
        sound_rules.contains(&"render-unverified"),
        "{sound_rules:?}"
    );

    let flawed = page().replace(
        "<h1>A clinic in Leeds</h1>",
        "<h1>Lorem ipsum</h1><div class=\"eyebrow\">NEW</div>",
    );
    let flawed = flawed.replace("background:var(--ground)", "background:#f4f4f4");
    let report = gate_group::audit(&AuditRequest {
        html: &flawed,
        artifact_type: types_group::by_id("website"),
        system: None,
        deliberate: &[],
        render: None,
    });
    assert_eq!(report.verdict, "fail");
    let rules: Vec<&str> = report.findings.iter().map(|f| f.rule).collect();
    assert!(rules.contains(&"placeholder-copy"), "{rules:?}");
    assert!(rules.contains(&"tell-eyebrow"), "{rules:?}");
    assert!(
        report.findings.iter().any(|f| f.severity == Severity::Must),
        "a placeholder is a must"
    );
}

#[test]
fn the_wireframe_profile_does_not_judge_brand_rules() {
    let report = gate_group::audit(&AuditRequest {
        html: &page(),
        artifact_type: types_group::by_id("wireframe"),
        system: None,
        deliberate: &[],
        render: None,
    });
    assert_eq!(report.profile, "wireframe");
    assert!(!report.findings.iter().any(|f| f.rule == "token-drift"));
}

#[test]
fn a_system_binds_and_its_tokens_are_measured() {
    let root = temp_dir("system");
    let system = systems_group::DesignSystem::builtins().remove(0);
    assert!(system.contrast_findings().is_empty());
    let dir = system.bind(&root).expect("bind must write the system");
    assert!(dir.join("DESIGN.md").is_file());
    assert!(dir.join("tokens.css").is_file());
    let bound = systems_group::DesignSystem::bound(&root).expect("bound must read back");
    assert_eq!(bound.name, system.name);
    assert_eq!(bound.roles, system.roles);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_measured_width_is_judged_and_an_unmeasurable_one_is_named() {
    // The rendered half of the gate: what a browser measured becomes
    // findings, and a measurement it could not take becomes a finding too,
    // so an unchecked detail never reads as a clean one.
    let report = pantheon_design::render_group::RenderReport {
        widths: vec![pantheon_design::render_group::WidthReport {
            width: 390,
            height: 900,
            scroll_width: 430,
            clipped: vec!["body > main p cuts off its text".into()],
            text_over_image: vec![],
            unmeasured: vec!["body > main h1 puts text over a picture".into()],
        }],
        unavailable: None,
    };
    let gate = gate_group::audit(&AuditRequest {
        html: &page(),
        artifact_type: types_group::by_id("website"),
        system: None,
        deliberate: &[],
        render: Some(&report),
    });
    let rules: Vec<&str> = gate.findings.iter().map(|f| f.rule).collect();
    assert!(rules.contains(&"render-overflow-x"), "{rules:?}");
    assert!(rules.contains(&"render-clipped"), "{rules:?}");
    assert!(rules.contains(&"render-unmeasured"), "{rules:?}");
    assert!(
        !rules.contains(&"render-unverified"),
        "a measured page must not also report itself unverified: {rules:?}"
    );
    assert_eq!(gate.verdict, "fail");
}

#[test]
fn exports_that_need_a_rendered_page_refuse_by_name() {
    let root = temp_dir("export");
    let docs = vec![export_group::ArtboardDoc {
        studio: String::new(),
        name: "home".into(),
        html: page(),
        props: BTreeMap::new(),
        knobs: BTreeMap::new(),
    }];
    let zip = export_group::export(
        &root,
        export_group::ExportFormat::Zip,
        "Clinic",
        &docs,
        None,
    )
    .expect("a zip export needs no renderer");
    assert!(std::path::Path::new(&zip.path).is_file());
    for format in [
        export_group::ExportFormat::Pdf,
        export_group::ExportFormat::Pptx,
    ] {
        let err = export_group::export(&root, format, "Clinic", &docs, None).unwrap_err();
        assert_eq!(err.code, "DESIGN_EXPORT_UNAVAILABLE");
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn the_tool_dispatch_writes_a_versioned_artboard() {
    let root = temp_dir("dispatch-root");
    let data = temp_dir("dispatch-data");
    let opts = DesignOptions::new(root.clone(), data.clone());
    let out = pantheon_design::tools_group::dispatch(
        &opts,
        "design_write",
        &serde_json::json!({"name": "home", "html": page()}).to_string(),
    )
    .expect("design_write must work without a model");
    assert!(out.contains("\"version\": 1"), "{out}");
    let listed = pantheon_design::tools_group::dispatch(&opts, "design_list", "{}")
        .expect("design_list must work");
    assert!(listed.contains("home.html"), "{listed}");
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&data);
}

/// A renderer the test owns: it records every document it was asked to
/// capture and answers with a picture that carries that document's marker, so
/// an export that captured one screen twice, or wrote them out of order, can
/// never pass.
struct Recorder {
    captures: std::sync::Mutex<Vec<(u32, String)>>,
    scroll: u32,
}

impl Recorder {
    fn new(scroll: u32) -> Self {
        Self {
            captures: std::sync::Mutex::new(Vec::new()),
            scroll,
        }
    }

    fn markers(&self) -> Vec<String> {
        self.captures
            .lock()
            .unwrap()
            .iter()
            .map(|(_, marker)| marker.clone())
            .collect()
    }

    fn widths(&self) -> Vec<u32> {
        self.captures
            .lock()
            .unwrap()
            .iter()
            .map(|(width, _)| *width)
            .collect()
    }
}

/// The marker a page carries: the artboard's own name in the heading.
fn marker_of(html: &str) -> String {
    html.split("data-marker=\"")
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .unwrap_or_default()
        .to_string()
}

impl pantheon_design::render_group::Renderer for Recorder {
    fn render(
        &self,
        req: &pantheon_design::render_group::RenderRequest,
    ) -> pantheon_design::Result<pantheon_design::render_group::RenderReport> {
        let widths = req
            .widths
            .iter()
            .map(|width| pantheon_design::render_group::WidthReport {
                width: *width,
                height: 900,
                scroll_width: self.scroll,
                clipped: vec![],
                text_over_image: vec![],
                unmeasured: vec![],
            })
            .collect();
        Ok(pantheon_design::render_group::RenderReport {
            widths,
            unavailable: None,
        })
    }

    fn capture(
        &self,
        req: &pantheon_design::render_group::CaptureRequest,
    ) -> pantheon_design::Result<pantheon_design::render_group::PageImage> {
        let html = std::fs::read_to_string(&req.file).unwrap_or_default();
        let marker = marker_of(&html);
        self.captures
            .lock()
            .unwrap()
            .push((req.width, marker.clone()));
        let mut jpeg = b"\xFF\xD8\xFF\xE0".to_vec();
        jpeg.extend_from_slice(marker.as_bytes());
        jpeg.extend_from_slice(b"\xFF\xD9");
        Ok(pantheon_design::render_group::PageImage {
            width: req.width,
            height: 900,
            jpeg,
        })
    }
}

fn marked_page(name: &str) -> String {
    page().replace(
        "<h1>A clinic in Leeds</h1>",
        &format!("<h1 data-marker=\"{name}\">A clinic in Leeds</h1>"),
    )
}

#[test]
fn a_measurement_reaches_the_gate_and_a_page_reaches_the_export() {
    // The desktop's path, end to end: the same renderer that measured a page
    // decides what the gate says, and its picture is what a PDF embeds - one
    // capture per artboard, in order.
    let root = temp_dir("rendered-root");
    let data = temp_dir("rendered-data");
    let mut opts = DesignOptions::new(root.clone(), data.clone());
    let recorder = std::sync::Arc::new(Recorder::new(1430));
    opts.renderer = recorder.clone();
    for name in ["home", "pricing"] {
        pantheon_design::tools_group::dispatch(
            &opts,
            "design_write",
            &serde_json::json!({"name": name, "html": marked_page(name)}).to_string(),
        )
        .expect("write");
    }

    let gate: serde_json::Value = serde_json::from_str(
        &pantheon_design::tools_group::dispatch(
            &opts,
            "design_gate",
            &serde_json::json!({"name": "home"}).to_string(),
        )
        .expect("gate"),
    )
    .unwrap();
    let rules: Vec<&str> = gate["findings"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|finding| finding["rule"].as_str())
        .collect();
    assert!(
        rules.contains(&"render-overflow-x"),
        "a page wider than the screen is a finding, not a pass: {rules:?}"
    );
    assert!(!rules.contains(&"render-unverified"), "{rules:?}");

    let exported: serde_json::Value = serde_json::from_str(
        &pantheon_design::tools_group::dispatch(
            &opts,
            "design_export",
            &serde_json::json!({"format": "pdf", "title": "Clinic"}).to_string(),
        )
        .expect("export"),
    )
    .unwrap();
    assert_eq!(
        recorder.markers(),
        vec!["home".to_string(), "pricing".to_string()],
        "each artboard is captured once, in the order it is exported"
    );
    assert!(recorder.widths().iter().all(|width| *width > 0));
    let pdf = std::fs::read(exported["export"]["path"].as_str().unwrap()).unwrap();
    let first = pdf
        .windows(b"home".len())
        .position(|window| window == b"home")
        .expect("the first screen's picture is in the pdf");
    let second = pdf
        .windows(b"pricing".len())
        .position(|window| window == b"pricing")
        .expect("the second screen's picture is in the pdf");
    assert!(first < second, "the screens keep their order");
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&data);
}

#[test]
fn an_export_without_a_capture_refuses_instead_of_shipping_a_file() {
    struct Blind;
    impl pantheon_design::render_group::Renderer for Blind {
        fn render(
            &self,
            _req: &pantheon_design::render_group::RenderRequest,
        ) -> pantheon_design::Result<pantheon_design::render_group::RenderReport> {
            Ok(pantheon_design::render_group::RenderReport::unavailable(
                "no browser on this host",
            ))
        }
    }
    let root = temp_dir("blind-root");
    let data = temp_dir("blind-data");
    let mut opts = DesignOptions::new(root.clone(), data.clone());
    opts.renderer = std::sync::Arc::new(Blind);
    pantheon_design::tools_group::dispatch(
        &opts,
        "design_write",
        &serde_json::json!({"name": "home", "html": marked_page("home")}).to_string(),
    )
    .expect("write");
    let err = pantheon_design::tools_group::dispatch(
        &opts,
        "design_export",
        &serde_json::json!({"format": "pptx"}).to_string(),
    )
    .unwrap_err();
    assert_eq!(err.code, "DESIGN_NO_CAPTURE");
    assert!(
        err.remediation.contains("html") || err.remediation.contains("zip"),
        "{}",
        err.remediation
    );
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&data);
}
