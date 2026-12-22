/* Artboard documents are agent-authored HTML shown in a script-free sandbox. The sandbox
 * stops script; this policy stops the other outbound path, a remote image, stylesheet or
 * font the document named, so opening an artboard cannot report back to a third party.
 * The doctype stays first, or the frame would render in quirks mode and measure wrong. */
const ARTBOARD_CSP = "default-src 'none'; img-src data:; style-src 'unsafe-inline'; font-src data:; form-action 'none'";

export function artboardDocument(html: string): string {
  const meta = `<meta http-equiv="Content-Security-Policy" content="${ARTBOARD_CSP}">`;
  const doctype = html.match(/^\s*<!doctype[^>]*>/i)?.[0] ?? '';
  return `${doctype}${meta}${html.slice(doctype.length)}`;
}
