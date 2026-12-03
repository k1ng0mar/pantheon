//! The renderer, against a real browser.
//!
//! The unit tests in `render.rs` cover the plumbing: which folders may be
//! opened, what a refused command answers, what a missing browser says. They do
//! not establish that Chrome renders a page, measures it, and screenshots it -
//! that needs a machine with Chrome, so every test here is `#[ignore]` and the
//! ordinary suite reports them as ignored rather than passing.
//!
//! `.github/workflows/design-render.yml` runs them on a runner with Chrome:
//!
//! ```text
//! cargo test -p pantheon-web --test chrome_render -- --ignored --test-threads=1
//! ```
//!
//! One renderer per test, serialised: a headless browser per test is cheap, and
//! a shared one would let the recovery test kill the others' pages.

use pantheon_design::render_group::{
    CaptureRequest, PageImage, RenderReport, RenderRequest, Renderer,
};
use pantheon_web::render::ChromeRenderer;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

/// A document tall enough that "whole page" and "the viewport" differ.
fn tall_page(background: &str, height: u32) -> String {
    format!(
        "<!doctype html><html lang=\"en\"><head><title>Tall</title>\
<style>html,body{{margin:0}}body{{background:{background};height:{height}px}}</style>\
</head><body><h1>Tall page</h1></body></html>"
    )
}

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("pantheon-chrome-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// The renderer a real host builds: rooted at the staging folder and nothing
/// else, so a document outside it is refused.
fn renderer() -> Arc<ChromeRenderer> {
    Arc::new(ChromeRenderer::new(
        None,
        vec![pantheon_design::stage_dir()],
    ))
}

fn render(renderer: &ChromeRenderer, html: &str, widths: Vec<u32>) -> (PathBuf, RenderReport) {
    let file = pantheon_design::stage(html).expect("stage");
    let report = renderer
        .render(&RenderRequest {
            file: file.clone(),
            widths,
            profile: "website".into(),
            dark: false,
        })
        .expect("a render");
    (file, report)
}

fn capture(renderer: &ChromeRenderer, html: &str, width: u32) -> PageImage {
    let file = pantheon_design::stage(html).expect("stage");
    let page = renderer
        .capture(&CaptureRequest {
            file: file.clone(),
            width,
            height: 0,
            profile: "website".into(),
        })
        .expect("a capture");
    let _ = std::fs::remove_file(&file);
    page
}

/// The pixel size a JPEG declares in its frame header. The writers copy bytes
/// rather than decode, so this is the only thing worth trusting about a
/// picture: what the encoder wrote into it.
fn jpeg_size(bytes: &[u8]) -> (u32, u32) {
    assert_eq!(&bytes[..2], b"\xFF\xD8", "not a JPEG");
    let mut at = 2;
    while at + 9 < bytes.len() {
        assert_eq!(bytes[at], 0xFF, "lost the marker at {at}");
        let marker = bytes[at + 1];
        let length = u16::from_be_bytes([bytes[at + 2], bytes[at + 3]]) as usize;
        if (0xC0..=0xCF).contains(&marker) && marker != 0xC4 && marker != 0xC8 && marker != 0xCC {
            let height = u16::from_be_bytes([bytes[at + 5], bytes[at + 6]]) as u32;
            let width = u16::from_be_bytes([bytes[at + 7], bytes[at + 8]]) as u32;
            return (width, height);
        }
        at += 2 + length;
    }
    panic!("no frame header in the JPEG");
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

#[test]
#[ignore = "needs Chrome"]
fn a_tall_page_is_measured_and_captured_whole() {
    let renderer = renderer();
    let html = tall_page("#f4f1ea", 3200);
    let (file, report) = render(&renderer, &html, vec![1280]);
    let _ = std::fs::remove_file(&file);
    assert!(report.is_measured(), "{:?}", report.unavailable);
    let width = &report.widths[0];
    assert_eq!(width.width, 1280);
    assert!(
        width.height >= 3200,
        "the page is 3200px tall, measured {}",
        width.height
    );
    assert_eq!(width.scroll_width, 1280, "nothing hangs off the right edge");
    assert!(width.clipped.is_empty(), "{:?}", width.clipped);

    let page = capture(&renderer, &html, 1280);
    let (shot_width, shot_height) = jpeg_size(&page.jpeg);
    assert_eq!(page.width, 1280);
    assert_eq!(shot_width, 1280, "the picture is as wide as the page");
    assert!(
        (shot_height as i64 - width.height as i64).abs() <= 2,
        "the capture covers the measured page: picture {shot_height}, measured {}",
        width.height
    );
    assert!(page.jpeg.len() > 8_000, "a real page is not 8KB of nothing");
}

#[test]
#[ignore = "needs Chrome"]
fn two_widths_are_measured_and_reach_the_gate() {
    // A page that is 1200px wide inside a 390px screen scrolls sideways; the
    // gate must say so from what the browser measured, not from the source.
    let renderer = renderer();
    let html = "<!doctype html><html lang=\"en\"><head><title>Wide</title>\
<style>body{margin:0}#wide{width:1200px;height:400px;background:#123456}</style></head>\
<body><div id=\"wide\"></div><h1>Wide page</h1></body></html>";
    let file = pantheon_design::stage(html).expect("stage");
    let report = renderer
        .render(&RenderRequest {
            file: file.clone(),
            widths: vec![1280, 390],
            profile: "website".into(),
            dark: false,
        })
        .expect("a render");
    let _ = std::fs::remove_file(&file);
    assert!(report.is_measured(), "{:?}", report.unavailable);
    let phone = report
        .widths
        .iter()
        .find(|w| w.width == 390)
        .expect("a 390 measurement");
    assert!(
        phone.scroll_width >= 1200,
        "the browser should see 1200px of content, saw {}",
        phone.scroll_width
    );
    let laptop = report.widths.iter().find(|w| w.width == 1280).unwrap();
    assert!(
        laptop.scroll_width <= 1280,
        "at 1280 the same page fits, saw {}",
        laptop.scroll_width
    );

    let gate = pantheon_design::gate_group::audit(&pantheon_design::gate_group::AuditRequest {
        html,
        artifact_type: pantheon_design::types_group::by_id("website"),
        system: None,
        deliberate: &[],
        render: Some(&report),
    });
    let rules: Vec<&str> = gate.findings.iter().map(|f| f.rule).collect();
    assert!(rules.contains(&"render-overflow-x"), "{rules:?}");
    assert!(!rules.contains(&"render-unverified"), "{rules:?}");
}

#[test]
#[ignore = "needs Chrome"]
fn a_script_in_an_artboard_does_not_run() {
    // The staged copy declares `default-src 'none'`, so a design is a document
    // and not a program. The proof is a control: the same page without the
    // script measures the same height, so the script added nothing.
    let renderer = renderer();
    let scripted = "<!doctype html><html lang=\"en\"><head><title>Scripted</title></head>\
<body><script>document.write('<div style=\"height:3000px;background:red\"></div>')</script>\
<p>Text</p></body></html>";
    let plain = "<!doctype html><html lang=\"en\"><head><title>Plain</title></head>\
<body><p>Text</p></body></html>";
    let (file, ran) = render(&renderer, scripted, vec![1280]);
    let _ = std::fs::remove_file(&file);
    assert!(ran.is_measured(), "{:?}", ran.unavailable);
    let (file, control) = render(&renderer, plain, vec![1280]);
    let _ = std::fs::remove_file(&file);
    assert!(control.is_measured(), "{:?}", control.unavailable);
    assert_eq!(
        ran.widths[0].height, control.widths[0].height,
        "the script added nothing to the page"
    );
    assert!(
        ran.widths[0].height < 2000,
        "a page whose script did nothing is short; measured {}",
        ran.widths[0].height
    );
}

#[test]
#[ignore = "needs Chrome"]
fn each_artboard_takes_its_own_picture_into_the_export() {
    let renderer = renderer();
    let documents = [
        ("home", tall_page("#112233", 1600)),
        ("pricing", tall_page("#ddeeff", 2100)),
    ];
    let pages: Vec<PageImage> = documents
        .iter()
        .map(|(_, html)| capture(&renderer, html, 1280))
        .collect();
    assert_ne!(pages[0].jpeg, pages[1].jpeg, "two screens, two pictures");

    let root = temp_dir("export");
    let docs: Vec<pantheon_design::export_group::ArtboardDoc> = documents
        .iter()
        .map(|(name, html)| pantheon_design::export_group::ArtboardDoc {
            studio: String::new(),
            name: (*name).to_string(),
            html: html.clone(),
            props: BTreeMap::new(),
            knobs: BTreeMap::new(),
        })
        .collect();
    let out = pantheon_design::export_group::export_with_pages(
        &root,
        pantheon_design::export_group::ExportFormat::Pdf,
        "Clinic",
        &docs,
        None,
        &pages,
    )
    .expect("a pdf");
    let pdf = std::fs::read(&out.path).unwrap();
    let first = find(&pdf, &pages[0].jpeg).expect("the first screen's picture");
    let second = find(&pdf, &pages[1].jpeg).expect("the second screen's picture");
    assert!(first < second, "the pages keep the export order");
    assert_eq!(
        pdf.windows(b"/Filter /DCTDecode".len())
            .filter(|window| *window == b"/Filter /DCTDecode")
            .count(),
        2
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
#[ignore = "needs Chrome"]
fn a_failed_render_leaves_a_fresh_page_for_the_next() {
    let renderer = renderer();
    let html = tall_page("#ffffff", 900);
    // 60px is below the floor a page is rendered at, so the command fails
    // after the page exists: the renderer must drop that page rather than
    // measure the next document through it.
    let (file, broken) = render(&renderer, &html, vec![60]);
    let _ = std::fs::remove_file(&file);
    assert!(!broken.is_measured(), "a 60px render cannot be measured");

    let (file, good) = render(&renderer, &html, vec![1024]);
    let _ = std::fs::remove_file(&file);
    assert!(good.is_measured(), "the next render gets a page of its own");
    let width = good.widths.iter().find(|w| w.width == 1024).unwrap();
    assert_eq!(width.width, 1024);
    assert!(width.height >= 900, "measured {}px", width.height);
}

#[test]
#[ignore = "needs Chrome"]
fn concurrent_requests_do_not_mix_pages() {
    // One renderer, four pages of different heights at different widths: each
    // answer must describe its own document, which is only true if the pages
    // are not shared.
    let renderer = renderer();
    let jobs: Vec<(u32, u32)> = vec![(400, 600), (500, 900), (600, 1300), (700, 1900)];
    let mut handles = Vec::new();
    for (width, height) in jobs {
        let renderer = Arc::clone(&renderer);
        handles.push(std::thread::spawn(move || {
            let html = tall_page("#fafafa", height);
            let file = pantheon_design::stage(&html).expect("stage");
            let report = renderer
                .render(&RenderRequest {
                    file: file.clone(),
                    widths: vec![width],
                    profile: "website".into(),
                    dark: false,
                })
                .expect("a render");
            let page = renderer
                .capture(&CaptureRequest {
                    file: file.clone(),
                    width,
                    height: 0,
                    profile: "website".into(),
                })
                .expect("a capture");
            let _ = std::fs::remove_file(&file);
            (width, height, report, page)
        }));
    }
    for (index, handle) in handles.into_iter().enumerate() {
        let (width, height, report, page) = handle.join().expect("thread");
        assert!(
            report.is_measured(),
            "job {index}: {:?}",
            report.unavailable
        );
        let measured = report
            .widths
            .iter()
            .find(|w| w.width == width)
            .unwrap_or_else(|| panic!("job {index}: no {width} measurement"));
        assert!(
            measured.height >= height,
            "job {index}: expected at least {height}px, measured {}",
            measured.height
        );
        let (shot_width, _) = jpeg_size(&page.jpeg);
        assert_eq!(
            shot_width, width,
            "job {index}: the picture is its own width"
        );
    }
    let leftovers: Vec<String> = std::fs::read_dir(pantheon_design::stage_dir())
        .map(|entries| {
            entries
                .filter_map(|entry| entry.ok())
                .map(|entry| entry.file_name().to_string_lossy().to_string())
                .filter(|name| name.starts_with("page-"))
                .collect()
        })
        .unwrap_or_default();
    assert!(
        leftovers.is_empty(),
        "staged copies left behind: {leftovers:?}"
    );
}

/// The Chrome processes this test process started, so recovery can kill the
/// browser without touching anyone else's.
#[cfg(target_os = "linux")]
fn chrome_children() -> Vec<i32> {
    let parent = format!("PPid:\t{}", std::process::id());
    let mut children = Vec::new();
    if let Ok(entries) = std::fs::read_dir("/proc") {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if !name.chars().all(|character| character.is_ascii_digit()) {
                continue;
            }
            let status = std::fs::read_to_string(entry.path().join("status")).unwrap_or_default();
            if !status.lines().any(|line| line == parent) {
                continue;
            }
            let cmdline = std::fs::read_to_string(entry.path().join("cmdline")).unwrap_or_default();
            if (cmdline.contains("headless") || cmdline.contains("chrome"))
                && name.parse::<i32>().is_ok()
            {
                children.push(name.parse().unwrap());
            }
        }
    }
    children
}

#[cfg(target_os = "linux")]
fn kill(pid: i32) {
    use std::process::{Command, Stdio};
    let _ = Command::new("kill")
        .arg("-9")
        .arg(pid.to_string())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "needs Chrome"]
fn killing_the_browser_is_recovered_on_the_next_render() {
    let renderer = renderer();
    let html = tall_page("#eeeeee", 800);
    let (file, first) = render(&renderer, &html, vec![900]);
    let _ = std::fs::remove_file(&file);
    assert!(first.is_measured(), "{:?}", first.unavailable);

    let children = chrome_children();
    assert!(!children.is_empty(), "no chrome process to kill");
    for pid in &children {
        // SIGKILL: the connection has to break without the browser tidying up.
        kill(*pid);
    }
    std::thread::sleep(std::time::Duration::from_millis(500));

    // The next command finds its page dead, replaces the browser once, and
    // reports the retry's own answer - a measurement, not a stale failure.
    let (file, second) = render(&renderer, &html, vec![900]);
    let _ = std::fs::remove_file(&file);
    assert!(
        second.is_measured(),
        "a killed browser must be replaced, not reported as the page's fault: {:?}",
        second.unavailable
    );
    assert_eq!(second.widths[0].width, 900);
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "needs Chrome"]
fn dropping_the_renderer_closes_the_browser_and_its_files() {
    let stage = pantheon_design::stage_dir();
    let _ = std::fs::remove_dir_all(&stage);
    {
        let renderer = renderer();
        let page = capture(&renderer, &tall_page("#ffffff", 700), 800);
        assert!(!page.jpeg.is_empty());
        assert!(
            !chrome_children().is_empty(),
            "the capture should have started a browser"
        );
    }
    // Out of scope now: the browser must be gone, and so must its picture.
    for _ in 0..40 {
        if chrome_children().is_empty() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert!(
        chrome_children().is_empty(),
        "the browser outlived the renderer: {:?}",
        chrome_children()
    );
    let shots: Vec<String> = std::fs::read_dir(&stage)
        .map(|entries| {
            entries
                .filter_map(|entry| entry.ok())
                .map(|entry| entry.file_name().to_string_lossy().to_string())
                .filter(|name| name.starts_with("shot-"))
                .collect()
        })
        .unwrap_or_default();
    assert!(shots.is_empty(), "captures left behind: {shots:?}");
}
