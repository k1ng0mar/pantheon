//! export: one standalone document becomes a file a person can open, and a
//! format that cannot be produced says so instead of producing something
//! that looks like it worked.
//!
//! HTML, the ZIP folder, `DESIGN.md` and `HANDOFF.md` need nothing but the
//! document. PDF and PPTX need a rendered page per screen, so they run
//! through the host's renderer; without one the export refuses with the
//! reason and the formats that would work.

use crate::colour_group as colour;
use crate::document_group;
use crate::render_group::PageImage;
use crate::systems_group::DesignSystem;
use crate::{DesignError, Result};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ExportFormat {
    Html,
    Zip,
    DesignMd,
    Handoff,
    Pdf,
    Pptx,
}

impl ExportFormat {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "html" => Some(Self::Html),
            "zip" | "folder" => Some(Self::Zip),
            "design.md" | "design_md" | "designmd" => Some(Self::DesignMd),
            "handoff" | "handoff.md" | "handoff_md" => Some(Self::Handoff),
            "pdf" => Some(Self::Pdf),
            "pptx" | "powerpoint" => Some(Self::Pptx),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Html => "html",
            Self::Zip => "zip",
            Self::DesignMd => "design.md",
            Self::Handoff => "handoff",
            Self::Pdf => "pdf",
            Self::Pptx => "pptx",
        }
    }

    /// Needs a rendered page per screen, which only the host can produce.
    pub fn needs_render(self) -> bool {
        matches!(self, Self::Pdf | Self::Pptx)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ArtboardDoc {
    pub studio: String,
    pub name: String,
    pub html: String,
    /// the props/slider values the reader set, applied before export.
    pub props: BTreeMap<String, String>,
    pub knobs: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct ExportOutcome {
    pub format: &'static str,
    pub path: String,
    pub bytes: u64,
    /// what the reader should know: what was inlined, what was left out.
    pub notes: Vec<String>,
}

fn export_dir(root: &Path) -> Result<PathBuf> {
    let dir = document_group::design_dir(root, true)?
        .ok_or_else(|| DesignError::new("DESIGN_NO_DIR", "the design folder is unavailable"))?
        .join("export");
    std::fs::create_dir_all(&dir)
        .map_err(|e| DesignError::new("DESIGN_WRITE", format!("{}: {e}", dir.display())))?;
    Ok(dir)
}

/// A file name safe to write: the artboard rule, without the extension.
fn leaf(name: &str) -> Result<String> {
    let file = document_group::artboard_name(name)?;
    Ok(file.trim_end_matches(".html").to_string())
}

fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            other => out.push(other),
        }
    }
    out
}

/// The document every export starts from: props applied, sliders baked in.
pub fn standalone(doc: &ArtboardDoc) -> String {
    let with_props = document_group::apply_props(&doc.html, &doc.props);
    let knobs = document_group::read_knobs(&with_props);
    let css = document_group::knob_css(&knobs.knobs, &doc.knobs);
    if css.is_empty() {
        return with_props;
    }
    let block = format!("<style id=\"dh-knob-values\">{css}</style>");
    match with_props.to_ascii_lowercase().find("</head>") {
        Some(at) => {
            let mut out = String::with_capacity(with_props.len() + block.len());
            out.push_str(&with_props[..at]);
            out.push_str(&block);
            out.push_str(&with_props[at..]);
            out
        }
        None => format!("{block}{with_props}"),
    }
}

/// The tabbed view of several screens: one file a person can open.
fn index_html(title: &str, docs: &[ArtboardDoc]) -> String {
    let mut out = format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
<meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
<title>{}</title><style>body{{margin:0;font:14px/1.5 system-ui,sans-serif;background:#1b1b1b;color:#eee}}\
#tabs{{display:flex;gap:6px;padding:10px 14px;border-bottom:1px solid #333;overflow-x:auto}}\
#tabs a{{font:inherit;padding:6px 14px;border-radius:99px;border:1px solid #444;color:#ccc;text-decoration:none}}\
#tabs a.on{{background:#eee;color:#111}}iframe{{width:100%;height:calc(100vh - 54px);border:0;background:#fff}}</style>\
</head><body><div id=\"tabs\">",
        escape(title)
    );
    for (index, doc) in docs.iter().enumerate() {
        out.push_str(&format!(
            "<a href=\"{}.html\"{}>{}</a>",
            escape(&doc.name),
            if index == 0 { " class=\"on\"" } else { "" },
            escape(&doc.name)
        ));
    }
    out.push_str("</div><iframe src=\"");
    let first = docs
        .first()
        .map(|doc| doc.name.as_str())
        .unwrap_or_default();
    out.push_str(&escape(&format!("{first}.html")));
    out.push_str("\"></iframe></body></html>\n");
    out
}

/// Markdown inline text: collapse newlines so a field cannot open a new block,
/// and backslash-escape inline markdown punctuation so it cannot inject
/// emphasis, links, code, HTML, or table cells.
fn md_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\r' | '\n' => out.push(' '),
            '\\' | '`' | '*' | '_' | '[' | ']' | '<' | '>' | '#' | '|' => {
                out.push('\\');
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    out
}

fn handoff_md(title: &str, docs: &[ArtboardDoc], system: Option<&DesignSystem>) -> String {
    let mut out = format!("# {}: handoff\n\n", md_text(title));
    out.push_str("## Screens\n\n");
    for doc in docs {
        out.push_str(&format!(
            "- {} ({} x artboard, {} bytes, {} slide{})\n",
            md_text(&doc.name),
            document_group::width_of(&doc.html),
            standalone(doc).len(),
            document_group::slide_count(&doc.html),
            if document_group::slide_count(&doc.html) == 1 {
                ""
            } else {
                "s"
            }
        ));
    }
    if let Some(system) = system {
        out.push_str(&format!(
            "\n## Design system: {}\n\n",
            md_text(&system.name)
        ));
        out.push_str("| Role | Value | Pair | Contrast |\n| --- | --- | --- | --- |\n");
        for (foreground, background, target) in system.pairs() {
            let (Some(fg), Some(bg)) = (system.role(foreground), system.role(background)) else {
                continue;
            };
            let ratio = colour::contrast(fg, bg);
            out.push_str(&format!(
                "| {foreground} | {} | on {background} | {ratio:.2}:1 ({}) |\n",
                colour::hex(fg),
                if ratio >= target {
                    "pass"
                } else {
                    "below target"
                }
            ));
        }
        if !system.adjustments.is_empty() {
            out.push_str("\n### Adjustments\n\n");
            for note in &system.adjustments {
                out.push_str(&format!("- {}\n", md_text(note)));
            }
        }
        if !system.rules.is_empty() {
            out.push_str("\n### Rules\n\n");
            for rule in &system.rules {
                out.push_str(&format!("- {}\n", md_text(rule)));
            }
        }
    }
    out.push_str(
        "\n## Replace before shipping\n\n\
- Any photo sourced as an openly licensed stand-in, with its credit line.\n\
- Any number the brief did not supply.\n",
    );
    out
}

/// Export one format. `docs` is every screen going out together; a single
/// screen is the common case. PDF and PPTX need a rendered page per screen,
/// so through this path (a host that measured but did not capture) they
/// refuse with the reason and the formats that would work.
pub fn export(
    root: &Path,
    format: ExportFormat,
    title: &str,
    docs: &[ArtboardDoc],
    system: Option<&DesignSystem>,
) -> Result<ExportOutcome> {
    export_with_pages(root, format, title, docs, system, &[])
}

/// Export, handing the formats that need pixels the pages a renderer took.
/// `pages` is one image per document, in the same order.
pub fn export_with_pages(
    root: &Path,
    format: ExportFormat,
    title: &str,
    docs: &[ArtboardDoc],
    system: Option<&DesignSystem>,
    pages: &[PageImage],
) -> Result<ExportOutcome> {
    if docs.is_empty() {
        return Err(
            DesignError::new("DESIGN_NO_ARTBOARD", "there is no artboard to export")
                .with_remediation("write one with design_write"),
        );
    }
    let clean_title = leaf(title).unwrap_or_else(|_| "design".to_string());
    let dir = export_dir(root)?;
    let mut notes = Vec::new();
    match format {
        ExportFormat::Pdf | ExportFormat::Pptx => {
            require_pages(format, docs, pages)?;
            let (path, bytes, note) = if format == ExportFormat::Pdf {
                let path = dir.join(format!("{clean_title}.pdf"));
                let bytes = write_pdf(&path, title, pages)?;
                (
                    path,
                    bytes,
                    format!(
                        "one page per screen at {} x {} pixels, scaled to points",
                        pages[0].width, pages[0].height
                    ),
                )
            } else {
                let path = dir.join(format!("{clean_title}.pptx"));
                let bytes = write_pptx(&path, title, pages)?;
                (
                    path,
                    bytes,
                    format!(
                        "one slide per screen, each the rendered image at {} x {} pixels",
                        pages[0].width, pages[0].height
                    ),
                )
            };
            notes.push(note);
            Ok(ExportOutcome {
                format: format.as_str(),
                path: path.display().to_string(),
                bytes,
                notes,
            })
        }
        ExportFormat::Html => {
            let mut total = 0u64;
            for doc in docs {
                let html = standalone(doc);
                let path = dir.join(format!("{}.html", leaf(&doc.name)?));
                std::fs::write(&path, html.as_bytes()).map_err(|e| {
                    DesignError::new("DESIGN_WRITE", format!("{}: {e}", path.display()))
                })?;
                total += html.len() as u64;
            }
            if docs.len() > 1 {
                let index = index_html(title, docs);
                std::fs::write(dir.join("index.html"), index.as_bytes())
                    .map_err(|e| DesignError::new("DESIGN_WRITE", format!("index.html: {e}")))?;
                notes.push("index.html tabs between the screens".to_string());
            }
            Ok(ExportOutcome {
                format: "html",
                path: dir.display().to_string(),
                bytes: total,
                notes,
            })
        }
        ExportFormat::Zip => {
            let path = dir.join(format!("{clean_title}.zip"));
            let file = std::fs::File::create(&path).map_err(|e| {
                DesignError::new("DESIGN_WRITE", format!("{}: {e}", path.display()))
            })?;
            let mut zip = zip::ZipWriter::new(file);
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            let write =
                |zip: &mut zip::ZipWriter<std::fs::File>, name: &str, body: &str| -> Result<()> {
                    zip.start_file(name, options)
                        .map_err(|e| DesignError::new("DESIGN_WRITE", format!("{name}: {e}")))?;
                    zip.write_all(body.as_bytes())
                        .map_err(|e| DesignError::new("DESIGN_WRITE", format!("{name}: {e}")))
                };
            for doc in docs {
                write(
                    &mut zip,
                    &format!("{}.html", leaf(&doc.name)?),
                    &standalone(doc),
                )?;
            }
            write(&mut zip, "index.html", &index_html(title, docs))?;
            write(&mut zip, "HANDOFF.md", &handoff_md(title, docs, system))?;
            if let Some(system) = system {
                write(&mut zip, "DESIGN.md", &system.to_design_md())?;
            }
            let file = zip.finish().map_err(|e| {
                DesignError::new("DESIGN_WRITE", format!("{}: {e}", path.display()))
            })?;
            let bytes = file.metadata().map(|m| m.len()).unwrap_or(0);
            notes
                .push("one HTML per screen, plus index.html, HANDOFF.md and DESIGN.md".to_string());
            Ok(ExportOutcome {
                format: "zip",
                path: path.display().to_string(),
                bytes,
                notes,
            })
        }
        ExportFormat::DesignMd => {
            let system = system.ok_or_else(|| {
                DesignError::new(
                    "DESIGN_NO_SYSTEM",
                    "no design system is bound, so there are no tokens to export",
                )
                .with_remediation("bind one with design_system first")
            })?;
            let path = dir.join(format!("{clean_title}.DESIGN.md"));
            let text = system.to_design_md();
            std::fs::write(&path, text.as_bytes()).map_err(|e| {
                DesignError::new("DESIGN_WRITE", format!("{}: {e}", path.display()))
            })?;
            Ok(ExportOutcome {
                format: "design.md",
                path: path.display().to_string(),
                bytes: text.len() as u64,
                notes,
            })
        }
        ExportFormat::Handoff => {
            let path = dir.join(format!("{clean_title}.HANDOFF.md"));
            let text = handoff_md(title, docs, system);
            std::fs::write(&path, text.as_bytes()).map_err(|e| {
                DesignError::new("DESIGN_WRITE", format!("{}: {e}", path.display()))
            })?;
            Ok(ExportOutcome {
                format: "handoff",
                path: path.display().to_string(),
                bytes: text.len() as u64,
                notes,
            })
        }
    }
}

/// One rendered page per screen, or the honest reason there is none. A
/// document that was measured but never pictured cannot become a PDF.
fn require_pages(format: ExportFormat, docs: &[ArtboardDoc], pages: &[PageImage]) -> Result<()> {
    if pages.len() == docs.len() && pages.iter().all(|page| !page.jpeg.is_empty()) {
        return Ok(());
    }
    Err(DesignError::new(
        "DESIGN_EXPORT_UNAVAILABLE",
        format!(
            "{} needs one rendered page per screen and {} of {} screens were rendered",
            format.as_str(),
            pages.len(),
            docs.len()
        ),
    )
    .with_remediation("set a browser backend so the design can be captured, or export html or zip"))
}

/// A PDF string literal for the title: ASCII only, so no encoding dict is
/// needed, with the delimiters escaped.
fn pdf_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('(');
    for c in text.chars() {
        match c {
            '(' | ')' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            '\n' | '\r' => out.push(' '),
            c if c.is_ascii() => out.push(c),
            _ => out.push('?'),
        }
    }
    out.push(')');
    out
}

/// A one-page-per-screen PDF. Each page carries the JPEG the renderer took,
/// as a DCTDecode image, so nothing is re-encoded on the way out. Page
/// objects are numbered page, contents, image, in that order.
fn write_pdf(path: &Path, title: &str, pages: &[PageImage]) -> Result<u64> {
    struct Pdf {
        out: Vec<u8>,
        offsets: Vec<usize>,
    }

    impl Pdf {
        fn start() -> Self {
            let mut out = Vec::with_capacity(64 * 1024);
            out.extend_from_slice(b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n");
            Self {
                out,
                offsets: Vec::new(),
            }
        }

        fn object(&mut self, num: usize, body: &str) {
            self.offsets.push(self.out.len());
            self.out
                .extend_from_slice(format!("{num} 0 obj\n").as_bytes());
            self.out.extend_from_slice(body.as_bytes());
            self.out.extend_from_slice(b"\nendobj\n");
        }

        fn stream(&mut self, num: usize, dict: &str, payload: &[u8]) {
            self.offsets.push(self.out.len());
            self.out
                .extend_from_slice(format!("{num} 0 obj\n{dict}\nstream\n").as_bytes());
            self.out.extend_from_slice(payload);
            self.out.extend_from_slice(b"\nendstream\nendobj\n");
        }

        fn finish(mut self, info: usize) -> Vec<u8> {
            let xref = self.out.len();
            let size = self.offsets.len() + 1;
            self.out
                .extend_from_slice(format!("xref\n0 {size}\n0000000000 65535 f \n").as_bytes());
            for offset in &self.offsets {
                self.out
                    .extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
            }
            self.out.extend_from_slice(
                format!(
                    "trailer\n<< /Size {size} /Root 1 0 R /Info {info} 0 R >>\nstartxref\n{xref}\n%%EOF\n"
                )
                .as_bytes(),
            );
            self.out
        }
    }

    let count = pages.len();
    let kids = (0..count)
        .map(|index| format!("{} 0 R", 3 + index * 3))
        .collect::<Vec<_>>()
        .join(" ");
    let mut pdf = Pdf::start();
    pdf.object(1, "<< /Type /Catalog /Pages 2 0 R >>");
    pdf.object(
        2,
        &format!("<< /Type /Pages /Count {count} /Kids [ {kids} ] >>"),
    );
    for (index, page) in pages.iter().enumerate() {
        let number = 3 + index * 3;
        let (width, height) = (page.width.max(1), page.height.max(1));
        pdf.object(
            number,
            &format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {width} {height}] \
/Resources << /XObject << /Im0 {} 0 R >> >> /Contents {} 0 R >>",
                number + 2,
                number + 1
            ),
        );
        let content = format!("q\n{width} 0 0 {height} 0 0 cm\n/Im0 Do\nQ\n");
        pdf.stream(
            number + 1,
            &format!("<< /Length {} >>", content.len()),
            content.as_bytes(),
        );
        pdf.stream(
            number + 2,
            &format!(
                "<< /Type /XObject /Subtype /Image /Width {width} /Height {height} \
/ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /DCTDecode /Length {} >>",
                page.jpeg.len()
            ),
            &page.jpeg,
        );
    }
    let info = 3 + count * 3;
    pdf.object(
        info,
        &format!(
            "<< /Title {} /Creator (Pantheon Design Studio) /Producer (Pantheon) >>",
            pdf_text(title)
        ),
    );
    let bytes = pdf.finish(info);
    std::fs::write(path, &bytes)
        .map_err(|e| DesignError::new("DESIGN_WRITE", format!("{}: {e}", path.display())))?;
    Ok(bytes.len() as u64)
}

/// One slide per screen, the rendered image filling the frame. A deck of
/// pictures is what a design export is; nothing here re-draws the page.
const PPTX_HEAD: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n";
const NS_A: &str = "http://schemas.openxmlformats.org/drawingml/2006/main";
const NS_R: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
const NS_P: &str = "http://schemas.openxmlformats.org/presentationml/2006/main";
/// OOXML measures in English Metric Units; 9525 to the pixel at 96 dpi.
const EMU: f64 = 9525.0;

fn xml_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            other => out.push(other),
        }
    }
    out
}

/// The deck's title, in the drawing-properties part every writer expects.
fn pptx_doc_props(title: &str) -> String {
    format!(
        "{PPTX_HEAD}<cp:coreProperties \
xmlns:cp=\"http://schemas.openxmlformats.org/package/2006/metadata/core-properties\" \
xmlns:dc=\"http://purl.org/dc/elements/1.1/\"><dc:title>{}</dc:title>\
<dc:creator>Pantheon Design Studio</dc:creator></cp:coreProperties>",
        xml_escape(title)
    )
}

fn pptx_theme() -> String {
    format!(
        "{PPTX_HEAD}<a:theme xmlns:a=\"{NS_A}\" name=\"Pantheon\"><a:themeElements>\
<a:clrScheme name=\"Pantheon\"><a:dk1><a:sysClr val=\"windowText\" lastClr=\"000000\"/></a:dk1>\
<a:lt1><a:sysClr val=\"window\" lastClr=\"FFFFFF\"/></a:lt1>\
<a:dk2><a:srgbClr val=\"0F172A\"/></a:dk2><a:lt2><a:srgbClr val=\"F1F5F9\"/></a:lt2>\
<a:accent1><a:srgbClr val=\"0F62FE\"/></a:accent1><a:accent2><a:srgbClr val=\"C2410C\"/></a:accent2>\
<a:accent3><a:srgbClr val=\"15803D\"/></a:accent3><a:accent4><a:srgbClr val=\"6D28D9\"/></a:accent4>\
<a:accent5><a:srgbClr val=\"B91C1C\"/></a:accent5><a:accent6><a:srgbClr val=\"0E7490\"/></a:accent6>\
<a:hlink><a:srgbClr val=\"0563C1\"/></a:hlink><a:folHlink><a:srgbClr val=\"954F72\"/></a:folHlink>\
</a:clrScheme>\
<a:fontScheme name=\"Pantheon\">\
<a:majorFont><a:latin typeface=\"Calibri Light\"/><a:ea typeface=\"\"/><a:cs typeface=\"\"/></a:majorFont>\
<a:minorFont><a:latin typeface=\"Calibri\"/><a:ea typeface=\"\"/><a:cs typeface=\"\"/></a:minorFont>\
</a:fontScheme>\
<a:fmtScheme name=\"Pantheon\">\
<a:fillStyleLst><a:solidFill><a:schemeClr val=\"phClr\"/></a:solidFill>\
<a:solidFill><a:schemeClr val=\"phClr\"/></a:solidFill>\
<a:solidFill><a:schemeClr val=\"phClr\"/></a:solidFill></a:fillStyleLst>\
<a:lnStyleLst><a:ln w=\"6350\"><a:solidFill><a:schemeClr val=\"phClr\"/></a:solidFill></a:ln>\
<a:ln w=\"12700\"><a:solidFill><a:schemeClr val=\"phClr\"/></a:solidFill></a:ln>\
<a:ln w=\"19050\"><a:solidFill><a:schemeClr val=\"phClr\"/></a:solidFill></a:ln></a:lnStyleLst>\
<a:effectStyleLst><a:effectStyle><a:effectLst/></a:effectStyle>\
<a:effectStyle><a:effectLst/></a:effectStyle>\
<a:effectStyle><a:effectLst/></a:effectStyle></a:effectStyleLst>\
<a:bgFillStyleLst><a:solidFill><a:schemeClr val=\"phClr\"/></a:solidFill>\
<a:solidFill><a:schemeClr val=\"phClr\"/></a:solidFill>\
<a:solidFill><a:schemeClr val=\"phClr\"/></a:solidFill></a:bgFillStyleLst>\
</a:fmtScheme></a:themeElements></a:theme>"
    )
}

/// The empty shape tree every slide, layout and master starts from.
const PPTX_SP_TREE: &str = "<p:spTree><p:nvGrpSpPr><p:cNvPr id=\"1\" name=\"\"/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr>\
<p:grpSpPr><a:xfrm><a:off x=\"0\" y=\"0\"/><a:ext cx=\"0\" cy=\"0\"/><a:chOff x=\"0\" y=\"0\"/><a:chExt cx=\"0\" cy=\"0\"/></a:xfrm></p:grpSpPr>";

/// One slide: the screen's image, fitted into the deck's frame and centred.
fn pptx_slide(index: usize, page: &PageImage, cx: i64, cy: i64) -> String {
    let width = page.width.max(1) as f64;
    let height = page.height.max(1) as f64;
    let scale = (cx as f64 / (width * EMU)).min(cy as f64 / (height * EMU));
    let ext_cx = ((width * EMU * scale).round() as i64).max(1);
    let ext_cy = ((height * EMU * scale).round() as i64).max(1);
    let off_x = ((cx - ext_cx) / 2).max(0);
    let off_y = ((cy - ext_cy) / 2).max(0);
    format!(
        "{PPTX_HEAD}<p:sld xmlns:a=\"{NS_A}\" xmlns:r=\"{NS_R}\" xmlns:p=\"{NS_P}\"><p:cSld>\
{PPTX_SP_TREE}\
<p:pic><p:nvPicPr><p:cNvPr id=\"2\" name=\"Screen {index}\"/>\
<p:cNvPicPr><a:picLocks noChangeAspect=\"1\"/></p:cNvPicPr><p:nvPr/></p:nvPicPr>\
<p:blipFill><a:blip r:embed=\"rId1\"/><a:stretch><a:fillRect/></a:stretch></p:blipFill>\
<p:spPr><a:xfrm><a:off x=\"{off_x}\" y=\"{off_y}\"/><a:ext cx=\"{ext_cx}\" cy=\"{ext_cy}\"/></a:xfrm>\
<a:prstGeom prst=\"rect\"><a:avLst/></a:prstGeom></p:spPr></p:pic>\
</p:spTree></p:cSld><p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr></p:sld>"
    )
}

fn rels(rows: &[(String, &str, String)]) -> String {
    let mut out = format!(
        "{PPTX_HEAD}<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">"
    );
    for (id, kind, target) in rows {
        out.push_str(&format!(
            "<Relationship Id=\"{id}\" Type=\"http://schemas.openxmlformats.org/{kind}\" Target=\"{target}\"/>"
        ));
    }
    out.push_str("</Relationships>");
    out
}

fn write_pptx(path: &Path, title: &str, pages: &[PageImage]) -> Result<u64> {
    fn part(
        zip: &mut zip::ZipWriter<std::fs::File>,
        name: &str,
        body: &[u8],
        options: zip::write::SimpleFileOptions,
    ) -> Result<()> {
        zip.start_file(name, options)
            .map_err(|e| DesignError::new("DESIGN_WRITE", format!("{name}: {e}")))?;
        zip.write_all(body)
            .map_err(|e| DesignError::new("DESIGN_WRITE", format!("{name}: {e}")))
    }

    let file = std::fs::File::create(path)
        .map_err(|e| DesignError::new("DESIGN_WRITE", format!("{}: {e}", path.display())))?;
    let mut zip = zip::ZipWriter::new(file);
    let deflated = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    // JPEG is already compressed; storing it keeps the package size honest.
    let stored =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);

    let count = pages.len();
    let (cx, cy) = (
        (pages[0].width.max(1) as f64 * EMU).round() as i64,
        (pages[0].height.max(1) as f64 * EMU).round() as i64,
    );

    let mut types = format!(
        "{PPTX_HEAD}<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\">\
<Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/>\
<Default Extension=\"xml\" ContentType=\"application/xml\"/>\
<Default Extension=\"jpeg\" ContentType=\"image/jpeg\"/>\
<Override PartName=\"/docProps/core.xml\" ContentType=\"application/vnd.openxmlformats-package.core-properties+xml\"/>\
<Override PartName=\"/ppt/presentation.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.presentationml.presentation.main+xml\"/>\
<Override PartName=\"/ppt/slideMasters/slideMaster1.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.presentationml.slideMaster+xml\"/>\
<Override PartName=\"/ppt/slideLayouts/slideLayout1.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.presentationml.slideLayout+xml\"/>\
<Override PartName=\"/ppt/theme/theme1.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.theme+xml\"/>"
    );
    for index in 1..=count {
        types.push_str(&format!(
            "<Override PartName=\"/ppt/slides/slide{index}.xml\" \
ContentType=\"application/vnd.openxmlformats-officedocument.presentationml.slide+xml\"/>"
        ));
    }
    types.push_str("</Types>");
    part(&mut zip, "[Content_Types].xml", types.as_bytes(), deflated)?;
    part(
        &mut zip,
        "docProps/core.xml",
        pptx_doc_props(title).as_bytes(),
        deflated,
    )?;
    part(
        &mut zip,
        "_rels/.rels",
        rels(&[
            (
                "rId1".to_string(),
                "officeDocument/2006/relationships/officeDocument",
                "ppt/presentation.xml".to_string(),
            ),
            (
                "rId2".to_string(),
                "package/2006/relationships/metadata/core-properties",
                "docProps/core.xml".to_string(),
            ),
        ])
        .as_bytes(),
        deflated,
    )?;

    let mut presentation = format!(
        "{PPTX_HEAD}<p:presentation xmlns:a=\"{NS_A}\" xmlns:r=\"{NS_R}\" xmlns:p=\"{NS_P}\">\
<p:sldMasterIdLst><p:sldMasterId id=\"2147483648\" r:id=\"rId1\"/></p:sldMasterIdLst><p:sldIdLst>"
    );
    for index in 0..count {
        presentation.push_str(&format!(
            "<p:sldId id=\"{}\" r:id=\"rId{}\"/>",
            256 + index,
            index + 2
        ));
    }
    presentation.push_str(&format!(
        "</p:sldIdLst><p:sldSz cx=\"{cx}\" cy=\"{cy}\"/><p:notesSz cx=\"6858000\" cy=\"9144000\"/>\
<p:defaultTextStyle/></p:presentation>"
    ));
    part(
        &mut zip,
        "ppt/presentation.xml",
        presentation.as_bytes(),
        deflated,
    )?;

    let mut presentation_rels = vec![(
        "rId1".to_string(),
        "officeDocument/2006/relationships/slideMaster",
        "slideMasters/slideMaster1.xml".to_string(),
    )];
    for index in 0..count {
        presentation_rels.push((
            format!("rId{}", index + 2),
            "officeDocument/2006/relationships/slide",
            format!("slides/slide{}.xml", index + 1),
        ));
    }
    presentation_rels.push((
        format!("rId{}", count + 2),
        "officeDocument/2006/relationships/theme",
        "theme/theme1.xml".to_string(),
    ));
    part(
        &mut zip,
        "ppt/_rels/presentation.xml.rels",
        rels(&presentation_rels).as_bytes(),
        deflated,
    )?;

    let master = format!(
        "{PPTX_HEAD}<p:sldMaster xmlns:a=\"{NS_A}\" xmlns:r=\"{NS_R}\" xmlns:p=\"{NS_P}\"><p:cSld>\
<p:bg><p:bgRef idx=\"1001\"><a:schemeClr val=\"bg1\"/></p:bgRef></p:bg>{PPTX_SP_TREE}\
</p:spTree></p:cSld><p:clrMap bg1=\"lt1\" tx1=\"dk1\" bg2=\"lt2\" tx2=\"dk2\" accent1=\"accent1\" \
accent2=\"accent2\" accent3=\"accent3\" accent4=\"accent4\" accent5=\"accent5\" accent6=\"accent6\" \
hlink=\"hlink\" folHlink=\"folHlink\"/>\
<p:sldLayoutIdLst><p:sldLayoutId id=\"2147483649\" r:id=\"rId1\"/></p:sldLayoutIdLst></p:sldMaster>"
    );
    part(
        &mut zip,
        "ppt/slideMasters/slideMaster1.xml",
        master.as_bytes(),
        deflated,
    )?;
    part(
        &mut zip,
        "ppt/slideMasters/_rels/slideMaster1.xml.rels",
        rels(&[
            (
                "rId1".to_string(),
                "officeDocument/2006/relationships/slideLayout",
                "../slideLayouts/slideLayout1.xml".to_string(),
            ),
            (
                "rId2".to_string(),
                "officeDocument/2006/relationships/theme",
                "../theme/theme1.xml".to_string(),
            ),
        ])
        .as_bytes(),
        deflated,
    )?;

    let layout = format!(
        "{PPTX_HEAD}<p:sldLayout xmlns:a=\"{NS_A}\" xmlns:r=\"{NS_R}\" xmlns:p=\"{NS_P}\" \
type=\"blank\" preserve=\"1\"><p:cSld name=\"Blank\">{PPTX_SP_TREE}</p:spTree></p:cSld>\
<p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr></p:sldLayout>"
    );
    part(
        &mut zip,
        "ppt/slideLayouts/slideLayout1.xml",
        layout.as_bytes(),
        deflated,
    )?;
    part(
        &mut zip,
        "ppt/slideLayouts/_rels/slideLayout1.xml.rels",
        rels(&[(
            "rId1".to_string(),
            "officeDocument/2006/relationships/slideMaster",
            "../slideMasters/slideMaster1.xml".to_string(),
        )])
        .as_bytes(),
        deflated,
    )?;
    part(
        &mut zip,
        "ppt/theme/theme1.xml",
        pptx_theme().as_bytes(),
        deflated,
    )?;

    for (index, page) in pages.iter().enumerate() {
        let slide = pptx_slide(index + 1, page, cx, cy);
        part(
            &mut zip,
            &format!("ppt/slides/slide{}.xml", index + 1),
            slide.as_bytes(),
            deflated,
        )?;
        part(
            &mut zip,
            &format!("ppt/slides/_rels/slide{}.xml.rels", index + 1),
            rels(&[
                (
                    "rId1".to_string(),
                    "officeDocument/2006/relationships/image",
                    format!("../media/image{}.jpeg", index + 1),
                ),
                (
                    "rId2".to_string(),
                    "officeDocument/2006/relationships/slideLayout",
                    "../slideLayouts/slideLayout1.xml".to_string(),
                ),
            ])
            .as_bytes(),
            deflated,
        )?;
        part(
            &mut zip,
            &format!("ppt/media/image{}.jpeg", index + 1),
            &page.jpeg,
            stored,
        )?;
    }

    let file = zip
        .finish()
        .map_err(|e| DesignError::new("DESIGN_WRITE", format!("{}: {e}", path.display())))?;
    Ok(file.metadata().map(|m| m.len()).unwrap_or(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Temp(PathBuf);
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn checkout() -> Temp {
        let dir = std::env::temp_dir().join(format!(
            "pantheon-design-export-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Temp(dir.canonicalize().unwrap())
    }

    fn doc(name: &str) -> ArtboardDoc {
        ArtboardDoc {
            studio: String::new(),
            name: name.to_string(),
            html: "<!doctype html><html lang=\"en\"><head><title>x</title>\
<script type=\"application/json\" id=\"dh-props\">{\"props\":[{\"key\":\"name\",\"label\":\"Name\",\"type\":\"text\",\"default\":\"Acme\"}]}</script>\
<style>:root{--accent:#c2410c}h1{color:var(--accent)}</style></head>\
<body><h1>{{name}}</h1></body></html>"
                .to_string(),
            props: BTreeMap::new(),
            knobs: BTreeMap::from([("--accent".to_string(), "#b3341f".to_string())]),
        }
    }

    #[test]
    fn html_export_applies_props_and_bakes_sliders() {
        let t = checkout();
        let out = export(&t.0, ExportFormat::Html, "Clinic", &[doc("home")], None).unwrap();
        assert_eq!(out.format, "html");
        let path = PathBuf::from(&out.path).join("home.html");
        let text = std::fs::read_to_string(path).unwrap();
        assert!(text.contains("<h1>Acme</h1>"), "{text}");
        assert!(text.contains("--accent: #b3341f"));
        assert!(text.find("--accent: #b3341f").unwrap() < text.find("</head>").unwrap());
    }

    #[test]
    fn the_zip_carries_every_screen_handoff_and_the_system() {
        let t = checkout();
        let system = DesignSystem::builtins().remove(0);
        let out = export(
            &t.0,
            ExportFormat::Zip,
            "Clinic",
            &[doc("home"), doc("pricing")],
            Some(&system),
        )
        .unwrap();
        let bytes = std::fs::read(&out.path).unwrap();
        let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes)).unwrap();
        let mut names: Vec<String> = (0..archive.len())
            .map(|i| {
                archive
                    .by_index(i)
                    .expect("entry")
                    .name()
                    .expect("a part name")
                    .to_string()
            })
            .collect();
        names.sort();
        assert_eq!(
            names,
            vec![
                "DESIGN.md",
                "HANDOFF.md",
                "home.html",
                "index.html",
                "pricing.html"
            ]
        );
        let mut handoff = String::new();
        use std::io::Read;
        archive
            .by_name("HANDOFF.md")
            .unwrap()
            .read_to_string(&mut handoff)
            .unwrap();
        assert!(handoff.contains("## Screens"));
        assert!(handoff.contains("Ink"));
        assert!(handoff.contains("pass"));
    }

    #[test]
    fn pdf_and_pptx_refuse_with_a_reason_and_a_way_forward() {
        let t = checkout();
        for format in [ExportFormat::Pdf, ExportFormat::Pptx] {
            let err = export(&t.0, format, "Clinic", &[doc("home")], None).unwrap_err();
            assert_eq!(err.code, "DESIGN_EXPORT_UNAVAILABLE");
            assert!(err.remediation.contains("html"));
        }
    }

    #[test]
    fn formats_parse_and_design_md_needs_a_system() {
        assert_eq!(ExportFormat::parse("PDF"), Some(ExportFormat::Pdf));
        assert_eq!(ExportFormat::parse("folder"), Some(ExportFormat::Zip));
        assert!(ExportFormat::parse("figma").is_none());
        let t = checkout();
        let err = export(&t.0, ExportFormat::DesignMd, "Clinic", &[doc("home")], None).unwrap_err();
        assert_eq!(err.code, "DESIGN_NO_SYSTEM");
    }
}

#[cfg(test)]
mod page_export_tests {
    use super::*;

    struct Temp(PathBuf);
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn checkout() -> Temp {
        let dir = std::env::temp_dir().join(format!(
            "pantheon-design-pages-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Temp(dir.canonicalize().unwrap())
    }

    /// The writers copy these bytes; they never decode them, so a header and
    /// a trailer are enough to prove the plumbing.
    fn page(width: u32, height: u32) -> PageImage {
        PageImage {
            width,
            height,
            jpeg: vec![0xFF, 0xD8, 0xFF, 0xE0, 0x10, 0x20, 0xFF, 0xD9],
        }
    }

    fn doc(name: &str) -> ArtboardDoc {
        ArtboardDoc {
            studio: String::new(),
            name: name.to_string(),
            html: "<!doctype html><html lang=\"en\"><head><title>x</title></head><body><h1>x</h1></body></html>"
                .to_string(),
            props: BTreeMap::new(),
            knobs: BTreeMap::new(),
        }
    }

    /// Resolve a relationship target against the folder its owning part lives
    /// in: `ppt/slides/_rels/slide1.xml.rels` owns `ppt/slides/`, and
    /// `ppt/_rels/presentation.xml.rels` owns `ppt/`.
    fn resolve(rels_name: &str, target: &str) -> String {
        let base = match rels_name.split_once("/_rels/") {
            Some((folder, _)) => folder,
            None => "",
        };
        let mut parts: Vec<&str> = base.split('/').filter(|p| !p.is_empty()).collect();
        for part in target.split('/') {
            match part {
                "" | "." => {}
                ".." => {
                    parts.pop();
                }
                other => parts.push(other),
            }
        }
        parts.join("/")
    }

    #[test]
    fn a_pdf_gets_one_page_per_screen_and_a_readable_xref() {
        let t = checkout();
        let pages = [page(1280, 800), page(1280, 900)];
        let out = export_with_pages(
            &t.0,
            ExportFormat::Pdf,
            "Clinic",
            &[doc("home"), doc("pricing")],
            None,
            &pages,
        )
        .unwrap();
        assert_eq!(out.format, "pdf");
        let bytes = std::fs::read(&out.path).unwrap();
        assert_eq!(&bytes[..8], b"%PDF-1.4");
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.contains("/Count 2"), "{text}");
        assert_eq!(text.matches("/Type /Page ").count(), 2);
        assert_eq!(text.matches("/Filter /DCTDecode").count(), 2);
        assert!(text.contains("(Clinic)"));
        // startxref names a byte offset that really is the xref table. The
        // pages are embedded as raw JPEG, so the offset is checked against the
        // bytes: the lossy text above moves by whatever it replaced.
        let marker = bytes
            .windows(b"startxref".len())
            .position(|window| window == b"startxref")
            .expect("a startxref")
            + b"startxref".len();
        let rest = &bytes[marker..];
        let first = rest.iter().position(u8::is_ascii_digit).expect("an offset");
        let last = first
            + rest[first..]
                .iter()
                .position(|byte| !byte.is_ascii_digit())
                .expect("the end of the offset");
        let offset: usize = std::str::from_utf8(&rest[first..last])
            .unwrap()
            .parse()
            .unwrap();
        assert!(bytes[offset..].starts_with(b"xref"), "offset {offset}");
        assert!(bytes.ends_with(b"%%EOF\n"));
    }

    #[test]
    fn a_pptx_names_every_part_it_references() {
        let t = checkout();
        let pages = [page(1920, 1080), page(1920, 1080), page(1920, 1080)];
        let docs: Vec<ArtboardDoc> = (1..=3).map(|n| doc(&format!("slide{n}"))).collect();
        let out = export_with_pages(&t.0, ExportFormat::Pptx, "Deck", &docs, None, &pages).unwrap();
        assert_eq!(out.format, "pptx");
        let bytes = std::fs::read(&out.path).unwrap();
        let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes)).unwrap();
        let names: Vec<String> = (0..archive.len())
            .map(|i| {
                archive
                    .by_index(i)
                    .expect("entry")
                    .name()
                    .expect("a part name")
                    .to_string()
            })
            .collect();
        for expected in [
            "[Content_Types].xml",
            "_rels/.rels",
            "docProps/core.xml",
            "ppt/presentation.xml",
            "ppt/_rels/presentation.xml.rels",
            "ppt/slideMasters/slideMaster1.xml",
            "ppt/slideMasters/_rels/slideMaster1.xml.rels",
            "ppt/slideLayouts/slideLayout1.xml",
            "ppt/slideLayouts/_rels/slideLayout1.xml.rels",
            "ppt/theme/theme1.xml",
            "ppt/slides/slide1.xml",
            "ppt/slides/_rels/slide3.xml.rels",
            "ppt/media/image3.jpeg",
        ] {
            assert!(
                names.contains(&expected.to_string()),
                "{expected} missing from {names:?}"
            );
        }
        // Every relationship in the package resolves to a part that exists.
        for name in names.iter().filter(|n| n.ends_with(".rels")) {
            let mut body = String::new();
            {
                use std::io::Read;
                archive
                    .by_name(name)
                    .unwrap()
                    .read_to_string(&mut body)
                    .unwrap();
            }
            let mut rest = body.as_str();
            let mut targets = 0;
            while let Some(at) = rest.find("Target=\"") {
                let after = &rest[at + "Target=\"".len()..];
                let end = after.find('"').unwrap();
                let target = &after[..end];
                assert!(
                    names.contains(&resolve(name, target)),
                    "{name} points at {target}, which is not in the package"
                );
                targets += 1;
                rest = &after[end..];
            }
            assert!(targets > 0, "{name} has no relationships");
        }
        // The slides the presentation names exist, and the deck is 16:9.
        let mut presentation = String::new();
        {
            use std::io::Read;
            archive
                .by_name("ppt/presentation.xml")
                .unwrap()
                .read_to_string(&mut presentation)
                .unwrap();
        }
        assert!(
            presentation.contains("<p:sldSz cx=\"18288000\" cy=\"10287000\"/>"),
            "{presentation}"
        );
        assert_eq!(presentation.matches("<p:sldId ").count(), 3);
    }

    #[test]
    fn a_format_that_needs_pages_refuses_when_the_count_is_short() {
        let t = checkout();
        let err = export_with_pages(
            &t.0,
            ExportFormat::Pdf,
            "Clinic",
            &[doc("home"), doc("pricing")],
            None,
            &[page(1280, 800)],
        )
        .unwrap_err();
        assert_eq!(err.code, "DESIGN_EXPORT_UNAVAILABLE");
        assert!(err.cause.contains("1 of 2"), "{}", err.cause);
        assert!(err.remediation.contains("html"));
    }

    #[test]
    fn each_screen_embeds_its_own_capture_in_order() {
        // The pages differ only in their bytes, so a writer that embedded one
        // picture twice, or wrote the screens out of order, fails here.
        let t = checkout();
        let first = PageImage {
            width: 1280,
            height: 800,
            jpeg: b"\xFF\xD8\xFF\xE0FIRST\xFF\xD9".to_vec(),
        };
        let second = PageImage {
            width: 1280,
            height: 800,
            jpeg: b"\xFF\xD8\xFF\xE0SECOND\xFF\xD9".to_vec(),
        };
        let docs = [doc("home"), doc("pricing")];

        let out = export_with_pages(
            &t.0,
            ExportFormat::Pdf,
            "Clinic",
            &docs,
            None,
            &[first.clone(), second.clone()],
        )
        .unwrap();
        let pdf = std::fs::read(&out.path).unwrap();
        let at = |needle: &[u8]| {
            pdf.windows(needle.len())
                .position(|window| window == needle)
                .unwrap_or_else(|| panic!("{needle:?} is not in the pdf"))
        };
        assert!(
            at(&first.jpeg) < at(&second.jpeg),
            "the first screen's picture comes first"
        );

        let out = export_with_pages(
            &t.0,
            ExportFormat::Pptx,
            "Deck",
            &docs,
            None,
            &[first.clone(), second.clone()],
        )
        .unwrap();
        let mut archive =
            zip::ZipArchive::new(std::io::Cursor::new(std::fs::read(&out.path).unwrap())).unwrap();
        let mut media: Vec<(String, Vec<u8>)> = Vec::new();
        for index in 0..archive.len() {
            let mut entry = archive.by_index(index).expect("entry");
            let name = entry.name().expect("a part name").to_string();
            if name.starts_with("ppt/media/") {
                use std::io::Read;
                let mut bytes = Vec::new();
                entry.read_to_end(&mut bytes).unwrap();
                media.push((name, bytes));
            }
        }
        let picture = |part: &str| {
            media
                .iter()
                .find(|(name, _)| name == part)
                .unwrap_or_else(|| panic!("{part} is not in the package: {media:?}"))
                .1
                .clone()
        };
        assert_eq!(picture("ppt/media/image1.jpeg"), first.jpeg);
        assert_eq!(picture("ppt/media/image2.jpeg"), second.jpeg);
    }
}
