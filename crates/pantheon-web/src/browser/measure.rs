//! The script that turns a rendered page into the numbers the design gate
//! judges: how wide the document actually is, what a box cuts off, and the
//! contrast of text that sits over a picture.
//!
//! It runs in the page, so it reads what the browser laid out rather than
//! what the HTML said. Everything it reports is measured; where it cannot
//! measure (text over a photograph with no colour behind it) it says so in
//! `unmeasured` rather than guessing, and the gate reports that as a gap.

/// The measurement expression for one viewport width. The result is the
/// JSON shape of `pantheon_design::WidthReport`.
pub fn measure_js(width: u32) -> String {
    format!(
        r#"(() => {{
  const W = {width};
  const de = document.documentElement;
  const body = document.body || de;
  const out = {{ width: W, height: 0, scroll_width: 0, clipped: [], text_over_image: [], unmeasured: [] }};
  out.scroll_width = Math.max(de.scrollWidth || 0, body.scrollWidth || 0);
  out.height = Math.max(de.scrollHeight || 0, body.scrollHeight || 0);
  const sel = (el) => {{
    const parts = [];
    for (let node = el; node && node.nodeType === 1; node = node.parentElement) {{
      if (node.tagName === 'BODY') {{ parts.unshift('body'); break; }}
      if (node.id && document.querySelectorAll('#' + CSS.escape(node.id)).length === 1) {{
        parts.unshift('#' + CSS.escape(node.id));
        break;
      }}
      const tag = node.tagName.toLowerCase();
      const same = node.parentElement
        ? [...node.parentElement.children].filter((c) => c.tagName === node.tagName)
        : [];
      parts.unshift(same.length > 1 ? tag + ':nth-of-type(' + (same.indexOf(node) + 1) + ')' : tag);
    }}
    return parts.join(' > ');
  }};
  const shown = (el) => {{
    const s = getComputedStyle(el);
    if (s.display === 'none' || s.visibility === 'hidden' || s.opacity === '0') return false;
    const r = el.getBoundingClientRect();
    return r.width > 0 && r.height > 0;
  }};
  // Every element that directly holds text: the ones a clipping check and a
  // contrast check are both about.
  const textful = [];
  const seen = new Set();
  const walker = document.createTreeWalker(body, NodeFilter.SHOW_TEXT);
  while (walker.nextNode()) {{
    const node = walker.currentNode;
    if (!node.nodeValue || !node.nodeValue.trim()) continue;
    const el = node.parentElement;
    if (!el || seen.has(el)) continue;
    seen.add(el);
    textful.push(el);
  }}
  // A box that hides the text inside it, by overflow or by ellipsis.
  for (const el of [...document.querySelectorAll('*')]) {{
    if (out.clipped.length >= 8) break;
    const text = el.textContent;
    if (!text || !text.trim() || !shown(el)) continue;
    const s = getComputedStyle(el);
    const hiddenY = s.overflowY === 'hidden' || s.overflowY === 'clip';
    const hiddenX = s.overflowX === 'hidden' || s.overflowX === 'clip';
    const cutY = hiddenY && el.clientHeight > 0 && el.scrollHeight > el.clientHeight + 2;
    const cutX = hiddenX && el.clientWidth > 0 && el.scrollWidth > el.clientWidth + 2;
    const ellipsis = s.textOverflow === 'ellipsis' && s.whiteSpace === 'nowrap'
      && el.clientWidth > 0 && el.scrollWidth > el.clientWidth + 2;
    if (!cutY && !cutX && !ellipsis) continue;
    const box = Math.round(el.clientWidth) + 'x' + Math.round(el.clientHeight);
    out.clipped.push(
      sel(el) + ' cuts off its text (' + box + 'px box, '
      + el.scrollWidth + 'x' + el.scrollHeight + 'px of content)'
    );
  }}
  // Composite a background colour over whatever is behind it, and measure
  // the text colour against that. A photograph cannot be sampled here, so
  // the text over one is reported unmeasured unless a colour scrim sits
  // between them.
  const colour = (value) => {{
    const m = /rgba?\(([^)]+)\)/.exec(value || '');
    if (!m) return null;
    const p = m[1].split(',').map((n) => parseFloat(n));
    return {{ r: p[0], g: p[1], b: p[2], a: p.length > 3 ? p[3] : 1 }};
  }};
  const blend = (top, under) => ({{
    r: top.r * top.a + under.r * (1 - top.a),
    g: top.g * top.a + under.g * (1 - top.a),
    b: top.b * top.a + under.b * (1 - top.a),
    a: 1,
  }});
  const luminance = (c) => {{
    const f = (v) => {{ v /= 255; return v <= 0.03928 ? v / 12.92 : Math.pow((v + 0.055) / 1.055, 2.4); }};
    return 0.2126 * f(c.r) + 0.7152 * f(c.g) + 0.0722 * f(c.b);
  }};
  const contrast = (a, b) => {{
    const l1 = luminance(a), l2 = luminance(b);
    return (Math.max(l1, l2) + 0.05) / (Math.min(l1, l2) + 0.05);
  }};
  const paper = {{ r: 255, g: 255, b: 255, a: 1 }};
  for (const el of textful) {{
    if (out.text_over_image.length >= 5 && out.unmeasured.length >= 5) break;
    if (!shown(el)) continue;
    let behind = paper;
    let picture = false;
    let scrim = null;
    for (let node = el; node && node.nodeType === 1; node = node.parentElement) {{
      const s = getComputedStyle(node);
      const paint = s.backgroundImage;
      if (paint && paint !== 'none') {{
        picture = true;
        scrim = colour(s.backgroundColor);
        break;
      }}
      const layer = colour(s.backgroundColor);
      if (layer && layer.a > 0) {{
        behind = blend(layer, behind);
        if (layer.a >= 0.999) break;
      }}
    }}
    if (!picture) continue;
    const ink = colour(getComputedStyle(el).color);
    if (!ink) continue;
    const backdrop = scrim && scrim.a > 0 ? blend(scrim, behind) : null;
    if (!backdrop) {{
      if (out.unmeasured.length < 5) {{
        out.unmeasured.push(
          sel(el) + ' puts text over a picture with no colour behind it: '
          + 'the contrast cannot be measured from the document alone'
        );
      }}
      continue;
    }}
    const ratio = contrast(blend(ink, backdrop), backdrop);
    out.text_over_image.push({{ selector: sel(el), ratio: Math.round(ratio * 10) / 10 }});
  }}
  return out;
}})()"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_script_carries_the_width_and_returns_the_report_shape() {
        let js = measure_js(390);
        assert!(js.contains("const W = 390;"));
        for key in [
            "\"scroll_width\"",
            "out.scroll_width",
            "out.height",
            "out.clipped",
            "out.text_over_image",
            "out.unmeasured",
        ] {
            assert!(js.contains(key), "{key}");
        }
        assert!(!js.contains("{{"), "format braces must be escaped");
    }

    #[test]
    fn a_photograph_without_a_scrim_is_reported_not_guessed() {
        let js = measure_js(1280);
        assert!(js.contains("cannot be measured from the document alone"));
        assert!(js.contains("backgroundImage"));
    }
}
