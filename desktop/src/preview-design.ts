import type { Artboard, DesignComment } from './design-canvas';

/* Browser-preview stand-ins for the design_* commands: two artboards and one comment. */

const HOME = `<!doctype html><html><head><style>
body{margin:0;font:16px system-ui,sans-serif;color:#1d1d1f}
header{display:flex;justify-content:space-between;padding:20px 40px;border-bottom:1px solid #eee}
main{padding:80px 40px}h1{font-size:44px;margin:0 0 16px}
.cta{display:inline-block;padding:12px 20px;border-radius:8px;background:#1d1d1f;color:#fff}
</style></head><body><header><strong>Orbit</strong><nav>Pricing · Docs</nav></header>
<main><h1 id="hero-title">Ship calmer releases</h1><p>Orbit watches every deploy for you.</p><a class="cta">Start free</a></main></body></html>`;
const PHONE = `<!doctype html><html><head><meta name="artboard-width" content="390"><style>
body{margin:0;font:15px system-ui,sans-serif}section{padding:24px}h2{margin:0 0 8px}li{padding:10px 0;border-bottom:1px solid #eee}
</style></head><body><section><h2>Deploys</h2><ul><li>api · 2 min ago</li><li>web · 1 h ago</li></ul></section></body></html>`;

export function createPreviewDesign() {
  const files = new Map<string, { html: string; modified: number }>([['home.html', { html: HOME, modified: 1 }], ['phone.html', { html: PHONE, modified: 1 }]]);
  let comments: DesignComment[] = [{ id: 'sample-1', artboard: 'home.html', selector: 'body > main > a', bbox: { x: 40, y: 230, width: 108, height: 44 }, text: 'Use the accent color here.', status: 'open', createdAt: Date.now() - 60_000 }];
  let clock = 1;
  const list = (): Artboard[] => [...files].sort(([a], [b]) => a.localeCompare(b)).map(([name, f]) => ({ name, path: `.pantheon/design/${name}`, size: f.html.length, modified: f.modified }));
  return {
    list,
    read(name: string): string { const file = files.get(name); if (!file) throw new Error(`No artboard named ${name}.`); return file.html; },
    comments: (): DesignComment[] => structuredClone(comments),
    saveComments(next: DesignComment[]): null { comments = structuredClone(next); return null; },
    /** What pantheon_design_write does; preview callers emit `design-changed` after. */
    write(name: string, html: string): Artboard { files.set(name, { html, modified: ++clock }); return list().find(a => a.name === name)!; },
    resolve(id: string, note?: string): void { comments = comments.map(c => c.id === id ? { ...c, status: 'resolved', note } : c); },
  };
}


/** Two artboards, one gate run and one set of sliders: enough for the preview
 *  to show every panel of the studio without inventing a verdict it did not
 *  compute. The gate reports `render-unverified`, exactly as the shipped window
 *  does on a host with no renderer. */
export function createPreviewStudio() {
  const design = createPreviewDesign();
  const versions = new Map<string, { v: number; kind: string; note: string; ts_ms: number }[]>([
    ['home.html', [{ v: 2, kind: 'write', note: 'edited in Design Studio', ts_ms: 2 }, { v: 1, kind: 'write', note: 'new artboard', ts_ms: 1 }]],
  ]);
  const knobs = [{ var: '--accent', label: 'Accent', type: 'color' as const, min: 0, max: 0, step: 0, default: '#b3341f' }];
  const values: Record<string, string> = { '--accent': '#b3341f' };
  let studioType = 'website';
  let exported = 0;
  type PreviewFinding = { rule: string; family: string; severity: string; message: string };
  const gate = (name: string, html: string) => {
    const findings: PreviewFinding[] = [{ rule: 'render-unverified', family: 'layout', severity: 'should', message: 'no renderer ran, so overflow, clipping and text over images are unmeasured on this machine' }];
    if (html.includes('Lorem ipsum')) findings.push({ rule: 'placeholder-copy', family: 'content', severity: 'must', message: 'Lorem ipsum is placeholder copy: it ships as nobody\u2019s words' });
    return { name, profile: studioType, verdict: findings.some(f => f.severity === 'must') ? 'fail' : 'pass', findings, waived: [], repairs: [], rendered: { unavailable: 'this host has no browser backend configured' }, system: null };
  };
  return {
    overview: () => ({
      folder: '.pantheon/design',
      artboards: design.list(),
      studios: [{ id: 1, name: '', artifact_type: studioType, brief: '', system: '' }],
      openComments: design.comments().filter(c => c.status === 'open').length,
      types: [
        { id: 'website', label: 'Website or landing page', blurb: 'A marketing or content page with one job: convert.', contract: [] },
        { id: 'slides', label: 'Slide deck', blurb: 'One idea per 16:9 frame.', contract: [] },
      ],
      system: { bound: null, builtin: ['Ink', 'Obsidian', 'Midnight'], library: [] },
    }),
    artboard: (name: string) => {
      const html = design.read(name);
      return {
        name,
        studio: '',
        html,
        width: /artboard-width" content="(\d+)/.exec(html) ? 390 : 1280,
        slides: 0,
        knobs,
        values,
        knobSource: 'derived',
        knobAudit: [] as [string, string][],
        versions: versions.get(name) ?? [],
        type: studioType,
        gate: gate(name, html),
      };
    },
    write: (name: string, html: string) => {
      design.write(name, html);
      const row = versions.get(name) ?? [];
      const v = (row[0]?.v ?? 0) + 1;
      versions.set(name, [{ v, kind: 'write', note: 'edited in Design Studio', ts_ms: Date.now() }, ...row]);
      return { saved: design.list().find(a => a.name === name), version: v };
    },
    knobs: (next: Record<string, string>) => { Object.assign(values, next); return { name: 'home.html', knobs, values, css: '' }; },
    gate: (name: string) => gate(name, design.read(name)),
    critique: () => { throw new Error('DESIGN_NO_CRITIC: no critic model is configured - pin a critic model in the [verify] aux slot, or skip the review'); },
    restore: (name: string, version: number) => {
      const row = versions.get(name) ?? [];
      const v = (row[0]?.v ?? 0) + 1;
      versions.set(name, [{ v, kind: 'restore', note: `restored v${version}`, ts_ms: Date.now() }, ...row]);
      return { saved: design.list().find(a => a.name === name), version: v };
    },
    type: (wanted?: string) => { if (wanted) studioType = wanted; return { studio: '', type: studioType, types: [] }; },
    system: (action: string) => action === 'list'
      ? { bound: null, builtin: ['Ink', 'Obsidian', 'Midnight'], library: [] }
      : action === 'import'
        ? { name: 'Imported', kind: 'css', bound: true, folder: '.pantheon/design/system', report: { tokens: 3, ignored: 0 }, contrast: [], adjustments: [] }
        : { bound: 'Ink', folder: '.pantheon/design/system', contrast: [], adjustments: [] },
    export: (format: string) => {
      if (format === 'pdf' || format === 'pptx') throw new Error(`DESIGN_EXPORT_UNAVAILABLE: ${format} needs one rendered page per screen and 0 of 1 screens were rendered - set a browser backend so the design can be captured, or export html or zip`);
      exported += 1;
      return { export: { format, path: `.pantheon/design/export/clinic.${format === 'handoff' || format === 'design.md' ? 'md' : 'html'}`, bytes: 2048 + exported, notes: [] } };
    },
    comments: () => ({ comments: design.comments() }),
    resolve: (id: string) => { design.resolve(id, 'done in preview'); return { resolved: design.comments().find(c => c.id === id) }; },
  };
}
