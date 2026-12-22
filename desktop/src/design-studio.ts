import './design-studio.css';
import { artboardDocument } from './design-frame';
import { escape, icon } from './dom';

/* The Design Studio workspace: a full-width view, not an inspector panel.
 *
 * Every command here is one call into the Rust subsystem through
 * `design_studio_*`. The window keeps no design state of its own beyond what it
 * has just read: artboards, versions, gate verdicts and sliders are the
 * subsystem's, so this view, the terminal and a run cannot disagree.
 */

export type Studio = { id: number; name: string; artifact_type: string; brief: string; system: string };
export type Artboard = { studio: string; name: string; path: string; size: number; modified: number };
export type ArtifactType = { id: string; label: string; blurb: string; contract: string[] };
export type Knob = { var: string; label: string; type: 'range' | 'color' | 'select'; min: number; max: number; step: number; unit?: string; options?: string[]; default: string };
export type Finding = { rule: string; family: string; severity: 'must' | 'should' | 'note'; message: string };
export type Gate = { profile: string; verdict: 'pass' | 'fail'; findings: Finding[]; waived: string[]; repairs: { rule: string; message: string }[]; rendered?: { unavailable?: string | null; widths?: { width: number }[] } | null; system?: string | null };
export type Version = { v: number; kind: string; note: string; ts_ms: number };
export type Critique = { verdict: 'ship' | 'fix'; summary: string; issues: { severity: 'P0' | 'P1'; issue: string; fix: string }[]; model: string };
export type Overview = { folder: string; artboards: Artboard[]; studios: Studio[]; openComments: number; types: ArtifactType[]; system: { bound?: string | null; builtin?: string[]; library?: string[] } };
export type ArtboardState = { name: string; studio: string; html: string; width: number; slides: number; knobs: Knob[]; values: Record<string, string>; knobSource: string; knobAudit: [string, string][]; versions: Version[]; type: string; gate: Gate };
export type DesignAsset = { id: string; title: string; url: string; page: string; state: 'discoverable' | 'licensed' | 'downloaded' | 'embedded'; credit: string; license: { name: string; url: string } | null; bytes: number; file: string };
export type AssetPreview = { id: string; data: string; bytes: number };
export type DesignComment = { id: string; artboard: string; studio?: string; selector: string; bbox: { x: number; y: number; width: number; height: number }; text: string; status: 'open' | 'resolved'; createdAt: number; note?: string };
export type StudioContext = { projectId: string; sessionId: string | null };

export type StudioHost = {
  call<T>(command: string, args?: Record<string, unknown>): Promise<T>;
  notify(text: string): void;
  /** The selected project and task, or null when none is open. */
  context(): StudioContext | null;
  /** Put a prompt in the composer without sending it. */
  compose(prompt: string): void;
};

type Pick = { selector: string; tag: string; text: string; box: { x: number; y: number; width: number; height: number } };

const MIN_ZOOM = 0.1, MAX_ZOOM = 3;

/** A CSS path from `body` that names one element: ids when unique, else nth-of-type. */
export function selectorPath(element: Element): string {
  const parts: string[] = [];
  for (let el: Element | null = element; el && el.tagName !== 'HTML'; el = el.parentElement) {
    const tag = el.tagName.toLowerCase();
    if (tag === 'body') { parts.unshift('body'); break; }
    if (el.id && el.ownerDocument.querySelectorAll(`#${CSS.escape(el.id)}`).length === 1) { parts.unshift(`#${CSS.escape(el.id)}`); break; }
    const same = el.parentElement ? [...el.parentElement.children].filter(c => c.tagName === el!.tagName) : [];
    parts.unshift(same.length > 1 ? `${tag}:nth-of-type(${same.indexOf(el) + 1})` : tag);
  }
  return parts.join(' > ');
}

/** The selector a finding names, when its message leads with one. */
export function findingSelector(message: string): string | null {
  const first = message.trim().split(/\s+/)[0]?.replace(/[:.,]$/, '') ?? '';
  return /^(?:body|#[\w-]+|[a-z][\w-]*)(?: *(?:>|>>) *[\w:#.[\]="'-]+)+$/i.test(first) || /^#[\w-]+$/.test(first) ? first : null;
}

/** The prompt "Send findings to the agent" puts in the composer. */
export function findingsPrompt(name: string, gate: Gate, comments: DesignComment[]): string {
  const lines: string[] = [];
  for (const finding of gate.findings.filter(f => f.severity !== 'note')) lines.push(`- [${finding.severity}] ${finding.rule}: ${finding.message}`);
  for (const comment of comments.filter(c => c.status === 'open')) lines.push(`- [comment ${comment.id}] ${comment.selector}: ${comment.text}`);
  if (!lines.length) return '';
  return `Please address these Design Studio findings on .pantheon/design/${name}. Change the artboard with design_write, then run design_gate again and resolve each comment with design_resolve.\n\n${lines.join('\n')}`;
}

export function mountDesignStudio(root: HTMLElement, host: StudioHost) {
  root.innerHTML = `<div class="ds-bar" role="toolbar" aria-label="Design studio">
      <label class="ds-field"><span>Studio</span><select data-ds="studio"></select></label>
      <label class="ds-field"><span>Type</span><select data-ds="type"></select></label>
      <button type="button" class="secondary-button" data-ds="new">${icon('plus')} New artboard</button>
      <span class="ds-spacer"></span>
      <button type="button" class="icon-button" data-ds="out" aria-label="Zoom out">${icon('minimize')}</button>
      <button type="button" class="ds-zoom" data-ds="fit" aria-label="Fit artboard">100%</button>
      <button type="button" class="icon-button" data-ds="in" aria-label="Zoom in">${icon('plus')}</button>
      <button type="button" class="icon-button" data-ds="reload" aria-label="Reload artboards">${icon('refresh')}</button>
    </div>
    <div class="ds-body">
      <nav class="ds-list" aria-label="Artboards"></nav>
      <section class="ds-stage" aria-label="Canvas">
        <div class="ds-viewport" tabindex="0">
          <div class="ds-world"><div class="ds-sheet"><iframe sandbox="allow-same-origin" referrerpolicy="no-referrer" title="Artboard"></iframe><div class="ds-pick" hidden></div></div></div>
          <p class="ds-empty" hidden></p>
        </div>
      </section>
      <aside class="ds-side" aria-label="Inspector">
        <nav class="ds-tabs" role="tablist">
          <button type="button" data-tab="element" class="selected">Element</button>
          <button type="button" data-tab="gate">Gate</button>
          <button type="button" data-tab="knobs">Knobs</button>
          <button type="button" data-tab="system">System</button>
          <button type="button" data-tab="comments">Comments</button>
          <button type="button" data-tab="assets">Assets</button>
          <button type="button" data-tab="versions">Versions</button>
          <button type="button" data-tab="document">HTML</button>
          <button type="button" data-tab="export">Export</button>
        </nav>
        <div class="ds-panel" data-panel="element"></div>
        <div class="ds-panel" data-panel="gate" hidden></div>
        <div class="ds-panel" data-panel="knobs" hidden></div>
        <div class="ds-panel" data-panel="system" hidden></div>
        <div class="ds-panel" data-panel="comments" hidden></div>
        <div class="ds-panel" data-panel="assets" hidden></div>
        <div class="ds-panel" data-panel="versions" hidden></div>
        <div class="ds-panel" data-panel="document" hidden></div>
        <div class="ds-panel" data-panel="export" hidden></div>
      </aside>
    </div>`;
  const $ = <T extends HTMLElement>(selector: string) => root.querySelector<T>(selector)!;
  const viewport = $('.ds-viewport'), world = $('.ds-world'), sheet = $<HTMLDivElement>('.ds-sheet'), frame = $<HTMLIFrameElement>('.ds-sheet iframe'), picker = $('.ds-pick'), empty = $('.ds-empty');
  const list = $('.ds-list');
  const tool = (name: string) => root.querySelector<HTMLElement>(`[data-ds="${name}"]`)!;
  // A new document starts from the stored slider values, not the ones baked in
  // when it was written.
  frame.addEventListener('load', () => { if (state) applyKnobs(); });

  let overview: Overview | null = null;
  let state: ArtboardState | null = null;
  let comments: DesignComment[] = [];
  let assets: DesignAsset[] = [];
  let previews: Record<string, string> = {};
  let critique: Critique | null = null;
  let critiqueError = '';
  let pick: Pick | null = null;
  let zoom = 1, pan = { x: 0, y: 0 };
  let tab = 'element';
  let visible = false, stale = true, contextKey = '', loading = false;
  let studio = '';
  let draftHtml = '';
  /// The document the canvas is showing, so a save, a restore or a switch to
  /// another artboard paints the one that arrived instead of the last one.
  let painted = '';

  const context = (): StudioContext | null => host.context();
  const failure = (error: unknown) => error instanceof Error ? error.message : String(error);
  const args = (): Record<string, unknown> | null => { const c = context(); return c && { projectId: c.projectId, sessionId: c.sessionId }; };

  function place(): void {
    world.style.transform = `translate(${pan.x}px, ${pan.y}px) scale(${zoom})`;
    tool('fit').textContent = `${Math.round(zoom * 100)}%`;
  }
  function fit(): void {
    if (!state) return;
    const vw = viewport.clientWidth - 48, vh = viewport.clientHeight - 48;
    zoom = Math.min(1, vw / state.width, vh / Math.max(240, sheet.clientHeight || 480)) || 0.5;
    zoom = Math.max(MIN_ZOOM, Math.min(MAX_ZOOM, zoom));
    pan = { x: Math.max(16, (viewport.clientWidth - state.width * zoom) / 2), y: 24 };
    place();
  }
  function say(text: string): void { empty.textContent = text; empty.hidden = !text; }

  /* ---- reading ---- */

  async function loadOverview(): Promise<void> {
    const key = args();
    if (!key) { say('Open a project to see its designs.'); return; }
    overview = await host.call<Overview>('design_studio_overview', key);
    renderList();
    renderPickers();
    await loadAssets();
    const wanted = state?.name ?? overview.artboards[0]?.name;
    const studioOf = state?.studio ?? overview.artboards[0]?.studio ?? '';
    if (wanted) await loadArtboard(wanted, studioOf);
    else { state = null; sheet.hidden = true; say('No artboards yet. Create one, or ask the agent for a screen.'); }
  }

  async function loadArtboard(name: string, studioName: string): Promise<void> {
    const key = args();
    if (!key) return;
    const wanted = state?.type ?? '';
    state = await host.call<ArtboardState>('design_studio_artboard', { ...key, name, studio: studioName, artifactType: wanted });
    studio = studioName;
    draftHtml = state.html;
    await loadComments();
    paint();
  }

  async function loadComments(): Promise<void> {
    const key = args();
    if (!key) return;
    const answer = await host.call<{ comments: DesignComment[] }>('design_studio_comments', { ...key, status: 'all' });
    comments = answer.comments;
  }

  /** The recorded assets: the subsystem's record, never a store here. */
  async function loadAssets(): Promise<void> {
    const key = args();
    if (!key) { assets = []; return; }
    const listed = await host.call<{ assets: DesignAsset[] }>('design_studio_asset', { ...key, action: 'list' });
    assets = listed.assets;
  }

  /* ---- painting ---- */

  function renderList(): void {
    if (!overview) { list.innerHTML = ''; return; }
    const groups = new Map<string, Artboard[]>();
    for (const board of overview.artboards) {
      const key = board.studio || '';
      groups.set(key, [...(groups.get(key) ?? []), board]);
    }
    const rows: string[] = [];
    for (const [name, boards] of groups) {
      rows.push(`<p class="ds-group">${escape(name || 'Default studio')}</p>`);
      for (const board of boards) {
        // An artboard with no studio lists under the default one, so compare the normalised names.
        const active = state?.name === board.name && (state?.studio ?? '') === (board.studio ?? '');
        rows.push(`<button type="button" class="ds-board${active ? ' selected' : ''}" data-board="${escape(board.name)}" data-studio="${escape(board.studio)}">${icon('sketch')}<span>${escape(board.name)}</span></button>`);
      }
    }
    const orphan = overview.studios.filter(s => !groups.has(s.name));
    for (const studioRow of orphan) rows.push(`<p class="ds-group">${escape(studioRow.name || 'Default studio')} <small>empty</small></p>`);
    list.innerHTML = rows.join('') || '<p class="ds-hint">No artboards yet.</p>';
  }

  function renderPickers(): void {
    const studioSelect = $<HTMLSelectElement>('[data-ds="studio"]');
    const typeSelect = $<HTMLSelectElement>('[data-ds="type"]');
    const studios = new Set<string>((overview?.studios ?? []).map(s => s.name));
    for (const board of overview?.artboards ?? []) studios.add(board.studio);
    studioSelect.innerHTML = [...studios].map(name => `<option value="${escape(name)}"${name === studio ? ' selected' : ''}>${escape(name || 'Default studio')}</option>`).join('') || '<option value="">Default studio</option>';
    typeSelect.innerHTML = [{ id: '', label: 'Undeclared' }, ...(overview?.types ?? [])].map(t => `<option value="${escape(t.id)}"${state?.type === t.id ? ' selected' : ''}>${escape(t.label)}</option>`).join('');
  }

  function paint(): void {
    sheet.hidden = !state;
    if (!state) { renderSide(); return; }
    sheet.style.width = `${state.width}px`;
    if (painted !== state.html || !frame.contentDocument?.documentElement) {
      // A different document: show it, and let the canvas fit its new width.
      painted = state.html;
      delete frame.dataset.fitted;
      frame.srcdoc = artboardDocument(state.html);
    } else {
      // The same document: the selection, the zoom and the scroll survive a
      // slider move.
      applyKnobs();
    }
    sheet.dataset.width = String(state.width);
    renderSide();
    requestAnimationFrame(() => { if (!frame.dataset.fitted) { frame.dataset.fitted = '1'; fit(); } });
  }

  function applyKnobs(): void {
    const doc = frame.contentDocument;
    if (!doc || !state) return;
    const pairs = state.knobs.filter(k => state!.values[k.var] !== undefined)
      .map(k => `${k.var}: ${state!.values[k.var]} !important;`);
    let style = doc.getElementById('dh-knob-values');
    if (!pairs.length) { style?.remove(); return; }
    if (!style) {
      style = doc.createElement('style');
      style.id = 'dh-knob-values';
      doc.head.append(style);
    }
    style.textContent = `:root { ${pairs.join(' ')} }`;
  }

  function renderSide(): void {
    for (const panel of root.querySelectorAll<HTMLElement>('.ds-panel')) panel.hidden = panel.dataset.panel !== tab;
    for (const button of root.querySelectorAll<HTMLElement>('.ds-tabs button')) button.classList.toggle('selected', button.dataset.tab === tab);
    const panel = root.querySelector<HTMLElement>(`.ds-panel[data-panel="${tab}"]`)!;
    switch (tab) {
      case 'element': panel.innerHTML = elementPanel(); break;
      case 'gate': panel.innerHTML = gatePanel(); break;
      case 'knobs': panel.innerHTML = knobsPanel(); break;
      case 'system': panel.innerHTML = systemPanel(); break;
      case 'comments': panel.innerHTML = commentsPanel(); break;
      case 'assets': panel.innerHTML = assetsPanel(); break;
      case 'versions': panel.innerHTML = versionsPanel(); break;
      case 'document': panel.innerHTML = documentPanel(); break;
      case 'export': panel.innerHTML = exportPanel(); break;
    }
    if (tab === 'document') {
      const area = panel.querySelector<HTMLTextAreaElement>('textarea')!;
      area.value = draftHtml;
      area.addEventListener('input', () => { draftHtml = area.value; });
    }
  }

  function elementPanel(): string {
    if (!pick) return '<p class="ds-hint">Click an element in the canvas to inspect it. Every edit goes through the document, so a change is a version.</p>';
    const { selector, tag, text, box } = pick;
    return `<dl class="ds-kv">
        <dt>Selector</dt><dd><code>${escape(selector)}</code></dd>
        <dt>Tag</dt><dd>${escape(tag)}</dd>
        <dt>Box</dt><dd>${Math.round(box.x)}, ${Math.round(box.y)} · ${Math.round(box.width)} × ${Math.round(box.height)}</dd>
        <dt>Text</dt><dd>${escape(text.slice(0, 400) || '(none)')}</dd>
      </dl>
      <div class="ds-row">
        <button type="button" class="secondary-button" data-ds="comment">${icon('chat')} Comment on this</button>
        <button type="button" class="secondary-button" data-ds="ask">${icon('play')} Ask the agent</button>
      </div>`;
  }

  function gatePanel(): string {
    if (!state) return '';
    const gate = state.gate;
    const rendered = gate.rendered?.unavailable ? `<p class="ds-gap">Rendered pass: ${escape(gate.rendered.unavailable)}</p>` : gate.rendered?.widths?.length ? `<p class="ds-ok">Measured at ${gate.rendered.widths.map(w => w.width).join(', ')} px</p>` : '';
    const findings = gate.findings.map(finding => {
      const selector = findingSelector(finding.message);
      const reveal = selector && frame.contentDocument?.querySelector(selector) ? `<button type="button" class="ds-link" data-reveal="${escape(selector)}">Show</button>` : '';
      return `<li class="ds-finding ${escape(finding.severity)}"><span class="ds-sev">${escape(finding.severity)}</span><div><code>${escape(finding.rule)}</code><p>${escape(finding.message)}</p></div>${reveal}</li>`;
    }).join('');
    const repairs = gate.repairs.map(r => `<li class="ds-finding note"><span class="ds-sev">fix</span><div><code>${escape(r.rule)}</code><p>${escape(r.message)}</p></div></li>`).join('');
    const waived = gate.waived.length ? `<p class="ds-gap">Waived: ${gate.waived.map(escape).join(', ')}</p>` : '';
    return `<div class="ds-verdict ${gate.verdict}">${escape(gate.verdict.toUpperCase())}<small>${escape(gate.profile)}</small></div>
      ${rendered}${waived}
      <ul class="ds-findings">${findings || repairs || '<li class="ds-hint">No findings.</li>'}</ul>
      <div class="ds-row">
        <button type="button" class="secondary-button" data-ds="gate">${icon('refresh')} Run the gate</button>
        <button type="button" class="secondary-button" data-ds="critic">${icon('chat')} Critique</button>
        <button type="button" class="secondary-button" data-ds="send-findings">Send to agent</button>
      </div>
      ${critique ? `<div class="ds-critique"><strong>${escape(critique.verdict.toUpperCase())}</strong><p>${escape(critique.summary)}</p>
        <ul>${critique.issues.map(i => `<li><b>${escape(i.severity)}</b> ${escape(i.issue)} → ${escape(i.fix)}</li>`).join('')}</ul>
        <small>by ${escape(critique.model)}</small></div>` : critiqueError ? `<p class="ds-gap">${escape(critiqueError)}</p>` : ''}`;
  }

  function knobsPanel(): string {
    if (!state) return '';
    if (!state.knobs.length) return '<p class="ds-hint">This design declares no sliders, and nothing in its <code>:root</code> is a length or colour it reads.</p>';
    const rows = state.knobs.map(knob => {
      const value = state!.values[knob.var] ?? knob.default;
      if (knob.type === 'color') return `<label class="ds-knob"><span>${escape(knob.label)}</span><input type="color" data-knob="${escape(knob.var)}" value="${escape(value)}"></label>`;
      if (knob.type === 'select') return `<label class="ds-knob"><span>${escape(knob.label)}</span><select data-knob="${escape(knob.var)}">${(knob.options ?? []).map(o => `<option value="${escape(o)}"${o === value ? ' selected' : ''}>${escape(o)}</option>`).join('')}</select></label>`;
      return `<label class="ds-knob"><span>${escape(knob.label)} <small>${escape(value)}</small></span><input type="range" data-knob="${escape(knob.var)}" min="${knob.min}" max="${knob.max}" step="${knob.step || 1}" value="${escape(value.replace(/[^\d.-]/g, ''))}"></label>`;
    }).join('');
    const audit = state.knobAudit ?? [];
    const gaps = audit.map(([rule, message]) => `<p class="ds-gap">${escape(rule)}: ${escape(message)}</p>`).join('');
    return `${gaps}<div class="ds-knobs">${rows}</div><p class="ds-hint">Sliders are saved per artboard and baked into every export; the document itself is untouched.</p>`;
  }

  function systemPanel(): string {
    const bound = state?.gate.system ?? overview?.system?.bound ?? '';
    const builtin = overview?.system?.builtin ?? [];
    const library = overview?.system?.library ?? [];
    const options = [...builtin, ...library].filter(name => name !== bound);
    return `${bound ? `<p class="ds-ok">Building inside <strong>${escape(bound)}</strong></p>` : '<p class="ds-hint">No design system bound. The gate can still judge the document, but token drift and contrast pairs need one.</p>'}
      ${options.length ? `<label class="ds-field"><span>Bind</span><select data-ds="bind">${options.map(name => `<option value="${escape(name)}">${escape(name)}</option>`).join('')}</select></label><button type="button" class="secondary-button" data-ds="bind-go">Bind it</button>` : ''}
      <label class="ds-field"><span>Import</span><textarea class="ds-css" data-system-css spellcheck="false" aria-label="Stylesheet CSS" placeholder="Paste a stylesheet: :root { --ground: #faf9f6; --text: #16150f; }"></textarea></label>
      <button type="button" class="secondary-button" data-ds="import-system">Import the CSS</button>
      <p class="ds-hint">An import reads hex custom properties only and saves the system to the library. A bound system writes <code>DESIGN.md</code> and <code>tokens.css</code> into the project's design folder, so it travels with the work.</p>`;
  }

  function commentsPanel(): string {
    const open = comments.filter(c => c.status === 'open');
    const rows = comments.map(comment => `<li class="ds-comment${comment.status === 'resolved' ? ' resolved' : ''}">
      <div><p>${escape(comment.text)}</p><small>${escape(comment.artboard)} · <code>${escape(comment.selector)}</code>${comment.note ? ` · ${escape(comment.note)}` : ''}</small></div>
      ${comment.status === 'open' ? `<button type="button" class="ds-link" data-resolve="${escape(comment.id)}">Resolve</button>` : `<button type="button" class="ds-link" data-reveal="${escape(comment.selector)}">Show</button>`}
    </li>`).join('');
    return `<p class="ds-hint">${open.length} open. Click an element, then "Comment on this" to add one.</p><ul class="ds-comments">${rows || '<li class="ds-hint">No comments yet.</li>'}</ul>`;
  }

  function assetsPanel(): string {
    const rows = assets.map(asset => {
      const licence = asset.license
        ? `${escape(asset.license.name)} <small>stated</small>`
        : '<small>no licence recorded</small>';
      const picture = previews[asset.id];
      const image = picture ? `<img src="${picture}" alt="${escape(asset.title || asset.id)}">` : '';
      const source = /^https?:\/\//.test(asset.url)
        ? `<a class="ds-link" href="${escape(asset.url)}" target="_blank" rel="noreferrer">Source</a>`
        : '';
      const actions = asset.state === 'licensed'
        ? `<button type="button" class="ds-link" data-asset-fetch="${escape(asset.id)}">Fetch</button>`
        : `<button type="button" class="ds-link" data-asset-preview="${escape(asset.id)}">Preview</button><button type="button" class="ds-link" data-asset-embed="${escape(asset.id)}">Embed</button>`;
      return `<li class="ds-asset"><div class="ds-thumb">${image}</div>
        <div><p>${escape(asset.title || asset.id)}</p><small>${escape(asset.state)}</small><small>${licence}</small>${asset.credit ? `<small>${escape(asset.credit)}</small>` : ''}</div>
        <div class="ds-row">${source}${actions}</div></li>`;
    }).join('');
    return `<p class="ds-hint">A licence here is what the source stated, as it was recorded; nothing here is verified. Embed inlines the copy, so the render policy stays as it is.</p>
      <div class="ds-row"><button type="button" class="secondary-button" data-ds="placeholder">${icon('plus')} Placeholder</button></div>
      <ul class="ds-assets">${rows || '<li class="ds-hint">No assets yet. Ask the agent for one, or place a placeholder.</li>'}</ul>`;
  }

  function versionsPanel(): string {
    if (!state) return '';
    const rows = state.versions.map(version => `<li><span>v${version.v}</span><small>${escape(version.kind)} ${version.note ? `· ${escape(version.note)}` : ''}</small><button type="button" class="ds-link" data-restore="${version.v}">Restore</button></li>`).join('');
    return `<p class="ds-hint">A restore comes back as a new version, so nothing is rewritten in place.</p><ul class="ds-versions">${rows || '<li class="ds-hint">No versions yet.</li>'}</ul>`;
  }

  function documentPanel(): string {
    return `<p class="ds-hint">The document as it is on disk. Saving writes a version; the canvas reloads from it.</p>
      <textarea class="ds-document" spellcheck="false" aria-label="Artboard HTML"></textarea>
      <div class="ds-row"><button type="button" class="primary-button" data-ds="save">Save</button><button type="button" class="secondary-button" data-ds="revert">Revert</button></div>`;
  }

  function exportPanel(): string {
    return `<label class="ds-field"><span>Format</span><select data-ds="format">
        <option value="html">HTML (one file per screen)</option>
        <option value="zip">ZIP (screens, handoff, design system)</option>
        <option value="handoff">HANDOFF.md</option>
        <option value="design.md">DESIGN.md</option>
        <option value="pdf">PDF</option>
        <option value="pptx">PPTX</option>
      </select></label>
      <button type="button" class="primary-button" data-ds="export">Export</button>
      <p class="ds-hint">PDF and PPTX need one rendered page per screen: they work where <code>[tools] browser</code> allows rendering, and say why they cannot otherwise.</p>
      <p class="ds-gap" data-export-note hidden></p>`;
  }

  /* ---- writing ---- */

  async function run<T>(work: Promise<T>): Promise<T | null> {
    try { return await work; } catch (error) { host.notify(failure(error)); return null; }
  }

  function knobValue(knob: Knob, raw: string): string {
    if (knob.type === 'range') return `${raw}${knob.unit ?? ''}`;
    return raw;
  }

  async function saveKnobs(values: Record<string, string>): Promise<void> {
    const key = args();
    if (!key || !state) return;
    const answer = await run(host.call<{ values: Record<string, string> }>('design_studio_knobs', { ...key, name: state.name, studio: state.studio, values }));
    if (!answer) return;
    state.values = answer.values;
    applyKnobs();
    renderSide();
  }

  async function saveHtml(): Promise<void> {
    const key = args();
    if (!key || !state) return;
    const saved = await run(host.call<{ version: number }>('design_studio_write', { ...key, name: state.name, studio: state.studio, html: draftHtml, note: 'edited in Design Studio' }));
    if (!saved) return;
    host.notify(`Saved ${state.name} as version ${saved.version}`);
    await loadArtboard(state.name, state.studio);
    await loadOverview();
  }

  function select(selector: string): void {
    const doc = frame.contentDocument;
    const element = doc?.querySelector(selector);
    if (!doc || !element) { pick = null; picker.hidden = true; renderSide(); return; }
    const box = element.getBoundingClientRect();
    pick = { selector, tag: element.tagName.toLowerCase(), text: (element.textContent ?? '').trim(), box: { x: box.x, y: box.y, width: box.width, height: box.height } };
    // The sheet lives inside the zoomed world, so the box is placed in
    // artboard pixels and the transform does the scaling.
    picker.hidden = false;
    picker.style.left = `${box.x}px`;
    picker.style.top = `${box.y}px`;
    picker.style.width = `${box.width}px`;
    picker.style.height = `${box.height}px`;
    element.scrollIntoView({ block: 'nearest' });
    renderSide();
  }

  function bindFrame(): void {
    const doc = frame.contentDocument;
    if (!doc) return;
    applyKnobs();
    doc.addEventListener('click', event => {
      event.preventDefault();
      event.stopPropagation();
      const target = event.target as Element | null;
      if (!target || target === doc.body || target === doc.documentElement) { pick = null; picker.hidden = true; renderSide(); return; }
      const box = target.getBoundingClientRect();
      pick = { selector: selectorPath(target), tag: target.tagName.toLowerCase(), text: (target.textContent ?? '').trim(), box: { x: box.x, y: box.y, width: box.width, height: box.height } };
      picker.hidden = false;
      picker.style.left = `${box.x}px`;
      picker.style.top = `${box.y}px`;
      picker.style.width = `${box.width}px`;
      picker.style.height = `${box.height}px`;
      tab = 'element';
      renderSide();
    }, true);
  }

  frame.addEventListener('load', bindFrame);

  /* ---- events ---- */

  viewport.addEventListener('wheel', event => {
    event.preventDefault();
    if (event.ctrlKey || event.metaKey) {
      const rect = viewport.getBoundingClientRect();
      const next = Math.max(MIN_ZOOM, Math.min(MAX_ZOOM, zoom * Math.exp(-event.deltaY / 300)));
      const px = event.clientX - rect.left, py = event.clientY - rect.top;
      pan = { x: px - (px - pan.x) * next / zoom, y: py - (py - pan.y) * next / zoom };
      zoom = next;
    } else {
      pan = { x: pan.x - event.deltaX, y: pan.y - event.deltaY };
    }
    place();
  }, { passive: false });

  let drag: { x: number; y: number; px: number; py: number; moved: boolean } | null = null;
  viewport.addEventListener('pointerdown', event => {
    if (event.button !== 0 || (event.target as Element).closest('.ds-sheet')) return;
    drag = { x: event.clientX, y: event.clientY, px: pan.x, py: pan.y, moved: false };
    viewport.setPointerCapture(event.pointerId);
  });
  viewport.addEventListener('pointermove', event => {
    if (!drag) return;
    const dx = event.clientX - drag.x, dy = event.clientY - drag.y;
    if (!drag.moved && Math.hypot(dx, dy) < 4) return;
    drag.moved = true;
    pan = { x: drag.px + dx, y: drag.py + dy };
    place();
  });
  viewport.addEventListener('pointerup', () => { drag = null; });

  list.addEventListener('click', event => {
    const row = (event.target as Element).closest<HTMLElement>('[data-board]');
    if (!row) return;
    void run(loadArtboard(row.dataset.board!, row.dataset.studio ?? ''));
  });

  root.addEventListener('click', event => {
    const target = event.target as Element;
    const tabButton = target.closest<HTMLElement>('.ds-tabs button');
    if (tabButton) { tab = tabButton.dataset.tab!; renderSide(); return; }
    const reveal = target.closest<HTMLElement>('[data-reveal]');
    if (reveal) { select(reveal.dataset.reveal!); return; }
    const restore = target.closest<HTMLElement>('[data-restore]');
    if (restore) {
      const key = args();
      if (!key || !state) return;
      void run(host.call('design_studio_restore', { ...key, name: state.name, studio: state.studio, version: Number(restore.dataset.restore) }))
        .then(async restored => { if (restored && state) { await loadArtboard(state.name, state.studio); await loadOverview(); } });
      return;
    }
    const fetchButton = target.closest<HTMLElement>('[data-asset-fetch]');
    if (fetchButton) { void fetchAsset(fetchButton.dataset.assetFetch!); return; }
    const previewButton = target.closest<HTMLElement>('[data-asset-preview]');
    if (previewButton) { void previewAsset(previewButton.dataset.assetPreview!); return; }
    const embedButton = target.closest<HTMLElement>('[data-asset-embed]');
    if (embedButton) { void embedAsset(embedButton.dataset.assetEmbed!); return; }
    const resolve = target.closest<HTMLElement>('[data-resolve]');
    if (resolve) {
      const key = args();
      if (!key) return;
      void run(host.call('design_studio_resolve', { ...key, id: resolve.dataset.resolve }))
        .then(async done => { if (done) { await loadComments(); renderSide(); } });
      return;
    }
    const action = target.closest<HTMLElement>('[data-ds]')?.dataset.ds;
    if (!action) return;
    const key = args();
    switch (action) {
      case 'in': zoom = Math.min(MAX_ZOOM, zoom * 1.25); place(); break;
      case 'out': zoom = Math.max(MIN_ZOOM, zoom * 0.8); place(); break;
      case 'fit': fit(); break;
      case 'reload': void refresh(); break;
      case 'new': void newArtboard(); break;
      case 'comment': void addComment(); break;
      case 'ask': {
        const prompt = pick ? `In .pantheon/design/${state?.name}, element \`${pick.selector}\`: ` : '';
        if (prompt) host.compose(prompt);
        break;
      }
      case 'gate': void runGate(); break;
      case 'critic': void runCritic(); break;
      case 'send-findings': {
        if (!state) break;
        const prompt = findingsPrompt(state.name, state.gate, comments);
        if (prompt) host.compose(prompt);
        break;
      }
      case 'save': void saveHtml(); break;
      case 'revert': if (state) { draftHtml = state.html; renderSide(); } break;
      case 'placeholder': {
        // The snippet is the subsystem's, not this view's: it composes a
        // prompt, and the agent places the figure through design_write.
        host.compose(`In .pantheon/design/${state?.name ?? 'this artboard'}, use design_asset with action "placeholder" for the image slot, paste the figure where the picture goes, then design_write.`);
        break;
      }
      case 'export': void runExport(); break;
      case 'bind-go': {
        const name = $<HTMLSelectElement>('[data-ds="bind"]')?.value ?? '';
        if (!key || !name) break;
        void run(host.call('design_studio_system', { ...key, action: 'bind', name }))
          .then(async bound => { if (bound) { await loadArtboard(state!.name, state!.studio); await loadOverview(); } });
        break;
      }
    }
  });

  root.addEventListener('change', event => {
    const target = event.target as HTMLInputElement | HTMLSelectElement;
    if (target.dataset.knob && state) {
      const knob = state.knobs.find(k => k.var === target.dataset.knob);
      if (!knob) return;
      state.values[knob.var] = knobValue(knob, target.value);
      applyKnobs();
      void saveKnobs({ [knob.var]: state.values[knob.var] });
      return;
    }
    if (target.dataset.ds === 'import-system') {
      const key = args();
      const css = root.querySelector<HTMLTextAreaElement>('[data-system-css]')?.value ?? '';
      if (!key || !css.trim()) { host.notify('Paste a stylesheet to import.'); return; }
      void run(host.call<{ name: string; bound: boolean; report?: { tokens: number } }>('design_studio_system', { ...key, action: 'import', css }))
        .then(async imported => {
          if (!imported) return;
          host.notify(`Imported ${imported.name} (${imported.report?.tokens ?? 0} tokens)`);
          if (state) await loadArtboard(state.name, state.studio);
          tab = 'system';
          renderSide();
        });
      return;
    }
    if (target.dataset.ds === 'type' && state) {
      const key = args();
      if (!key) return;
      void run(host.call('design_studio_type', { ...key, studio: state.studio, artifactType: target.value }))
        .then(async typed => { if (typed && state) await loadArtboard(state.name, state.studio); });
      return;
    }
    if (target.dataset.ds === 'studio') {
      const first = overview?.artboards.find(board => board.studio === target.value);
      const key = args();
      if (first) void run(loadArtboard(first.name, first.studio));
      else if (key) { studio = target.value; list.querySelectorAll('.ds-board').forEach(row => row.classList.remove('selected')); say(`The studio "${target.value || 'default'}" has no artboards yet. Create one.`); }
    }
  });

  root.addEventListener('input', event => {
    const target = event.target as HTMLInputElement;
    if (target.type !== 'range' || !target.dataset.knob || !state) return;
    const knob = state.knobs.find(k => k.var === target.dataset.knob);
    if (!knob) return;
    state.values[knob.var] = knobValue(knob, target.value);
    applyKnobs();
    const label = target.closest('.ds-knob')?.querySelector('small');
    if (label) label.textContent = state.values[knob.var];
  });

  async function newArtboard(): Promise<void> {
    const key = args();
    if (!key) return;
    const name = window.prompt('Artboard name (letters, digits, dot, dash)', 'screen');
    if (!name) return;
    const title = name.replace(/[-_.]+/g, ' ').trim() || 'Screen';
    const html = `<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1"><meta name="artboard-width" content="1280"><title>${escape(title)}</title>
<style>:root { --ground: #faf9f6; --text: #16150f; --muted: #57534a; --accent: #b3341f; }
body { margin: 0; background: var(--ground); color: var(--text); font: 16px/1.6 system-ui, sans-serif; }
main { max-width: 64rem; margin: 0 auto; padding: 96px 24px; }
h1 { font-size: 44px; line-height: 1.1; margin: 0 0 16px; }
p { color: var(--muted); max-width: 34rem; }</style></head>
<body><main><h1>${escape(title)}</h1><p>Replace this with the real content, or ask the agent to design it.</p></main></body></html>`;
    const saved = await run(host.call('design_studio_write', { ...key, name, studio, html, note: 'new artboard' }));
    if (!saved) return;
    await loadOverview();
    await loadArtboard(name.endsWith('.html') ? name : `${name}.html`, studio);
  }

  /** One asset's copy, fetched, previewed or inlined through the subsystem. */
  async function fetchAsset(id: string): Promise<void> {
    const key = args();
    if (!key) return;
    const saved = await run(host.call('design_studio_asset', { ...key, action: 'fetch', payload: { id } }));
    if (!saved) return;
    await loadAssets();
    renderSide();
  }

  async function previewAsset(id: string): Promise<void> {
    const key = args();
    if (!key) return;
    const answer = await run(host.call<{ preview: AssetPreview }>('design_studio_asset', { ...key, action: 'preview', payload: { id } }));
    if (!answer) return;
    previews[id] = answer.preview.data;
    renderSide();
  }

  async function embedAsset(id: string): Promise<void> {
    const key = args();
    if (!key || !state) return;
    const done = await run(host.call('design_studio_asset', { ...key, action: 'embed', payload: { id, name: state.name, studio: state.studio } }));
    if (!done) return;
    await loadArtboard(state.name, state.studio);
    await loadAssets();
    host.notify(`Embedded ${id} into ${state.name}`);
  }

  async function addComment(): Promise<void> {
    const key = args();
    if (!key || !state || !pick) return;
    const text = window.prompt(`Comment on ${pick.selector}`);
    if (!text) return;
    const comment: DesignComment = { id: crypto.randomUUID(), artboard: state.name, studio: state.studio, selector: pick.selector, bbox: pick.box, text, status: 'open', createdAt: Date.now() };
    const saved = await run(host.call('design_save_comments', { ...key, comments: [...comments, comment] }));
    if (saved === null) return;
    await loadComments();
    tab = 'comments';
    renderSide();
  }

  async function runGate(): Promise<void> {
    const key = args();
    if (!key || !state) return;
    const gate = await run(host.call<Gate>('design_studio_gate', { ...key, name: state.name, studio: state.studio, artifactType: state.type }));
    if (!gate) return;
    state.gate = gate;
    tab = 'gate';
    renderSide();
  }

  async function runCritic(): Promise<void> {
    const key = args();
    if (!key || !state) return;
    critiqueError = '';
    try {
      const answer = await host.call<{ critique: Critique }>('design_studio_critique', { ...key, name: state.name, studio: state.studio });
      critique = answer.critique;
    } catch (error) {
      critique = null;
      critiqueError = failure(error);
    }
    tab = 'gate';
    renderSide();
  }

  async function runExport(): Promise<void> {
    const key = args();
    if (!key || !state) return;
    const format = $<HTMLSelectElement>('[data-ds="format"]').value;
    const note = root.querySelector<HTMLElement>('[data-export-note]')!;
    try {
      const answer = await host.call<{ export: { format: string; path: string; bytes: number; notes: string[] } }>('design_studio_export', { ...key, format, name: state.name, studio: state.studio });
      note.hidden = false;
      note.textContent = `${answer.export.format} → ${answer.export.path} (${answer.export.bytes} bytes)${answer.export.notes.length ? ` · ${answer.export.notes.join(' · ')}` : ''}`;
    } catch (error) {
      note.hidden = false;
      note.textContent = failure(error);
    }
  }

  /** Reloads everything this view shows; a hidden studio makes no calls. */
  function refresh(): Promise<void> {
    if (!visible) { stale = true; return Promise.resolve(); }
    if (loading) return Promise.resolve();
    stale = false;
    loading = true;
    return loadOverview().catch(error => host.notify(failure(error))).finally(() => { loading = false; });
  }

  place();
  return {
    show(): void {
      visible = true;
      root.hidden = false;
      const c = context();
      const key = c ? `${c.projectId}:${c.sessionId ?? ''}` : '';
      if (stale || key !== contextKey) { contextKey = key; critique = null; pick = null; void refresh(); }
    },
    hide(): void { visible = false; root.hidden = true; },
    refresh: () => { stale = true; return refresh(); },
  };
}
