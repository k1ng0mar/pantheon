import { expect, test, type Page } from '@playwright/test';
import { readFileSync } from 'node:fs';

// The Design Studio workspace as a person uses it, mounted on its own with the
// preview host behind it. Two runs, because they are two different products:
//
//   - a host with the browser and critic grants: open a studio and an artboard,
//     edit the document and save it as a version, run the gate on what the
//     renderer measured, read the critic's review, restore an older version and
//     export a PDF;
//   - a host with neither grant: the gate, the critique and PDF/PPTX say why
//     they cannot help, while the artboard, the editor, the versions and the
//     html/zip exports keep working.
//
// The backend behind this view is covered by `cargo test --lib design_studio::`
// and by the real-Chrome suite; this is the window's half of the contract.

const errors = new WeakMap<Page, string[]>();
test.afterEach(async ({ page }) => { expect(errors.get(page) ?? []).toEqual([]); });

async function mount(page: Page, granted: boolean): Promise<void> {
  const runtime: string[] = [];
  errors.set(page, runtime);
  page.on('pageerror', error => runtime.push(error.message));
  page.on('console', message => { if (/Content Security Policy/i.test(message.text())) runtime.push(message.text()); });
  const csp = JSON.parse(readFileSync('src-tauri/tauri.conf.json', 'utf8'))
    .app.security.csp
    .replace("connect-src ipc: http://ipc.localhost", "connect-src 'self' ws: ipc: http://ipc.localhost");
  await page.route(url => new URL(url).pathname === '/', async route => {
    await route.fulfill({
      contentType: 'text/html',
      body: `<!doctype html><html lang="en" data-theme="dark"><head><meta charset="UTF-8"><meta http-equiv="Content-Security-Policy" content="${csp}"><meta name="viewport" content="width=device-width,initial-scale=1"><title>Design studio fixture</title></head><body style="margin:0;--bg:#fff;--text:#111;--panel:#fff"><section id="studio" class="design-studio" aria-label="Design Studio" style="position:fixed;inset:0;background:var(--bg,#fff)"></section></body></html>`,
    });
  });
  await page.goto('/');
  await page.evaluate(async (granted: boolean) => {
    const { mountDesignStudio } = await import('/src/design-studio.ts' as string);
    const { createPreviewStudio } = await import('/src/preview-design.ts' as string);
    const mock = createPreviewStudio();
    // The granted host: what the window renders once the browser and the
    // [verify] slot are there. The numbers are the shape the Rust commands
    // return, not invented UI state.
    const host = granted ? {
      ...mock,
      gate: (name: string) => ({
        ...mock.gate(name),
        verdict: 'pass',
        findings: [],
        rendered: { unavailable: null, widths: [{ width: 1280 }, { width: 390 }] },
      }),
      critique: () => ({
        critique: {
          verdict: 'fix',
          summary: 'Two headlines fight for the same attention.',
          issues: [{ severity: 'P0', issue: 'Two focal points', fix: 'Keep the hero only' }],
          model: 'cheap-mini',
        },
      }),
      export: (format: string) => ({ export: { format, path: `.pantheon/design/export/clinic.${format === 'handoff' || format === 'design.md' ? 'md' : format === 'zip' ? 'zip' : format}`, bytes: 40960, notes: [] } }),
    } : mock;
    const w = window as any;
    w.__studio = { calls: [] as string[], notes: [] as string[], composed: '' };
    document.body.innerHTML = '<section id="studio" class="design-studio" aria-label="Design Studio"></section>';
    const call = async (command: string, args: any = {}) => {
      w.__studio.calls.push(command);
      switch (command) {
        case 'design_studio_overview': return host.overview();
        case 'design_studio_artboard': return host.artboard(args.name);
        case 'design_studio_write': return host.write(args.name, args.html);
        case 'design_studio_knobs': return host.knobs(args.values);
        case 'design_studio_gate': return host.gate(args.name);
        case 'design_studio_critique': return host.critique();
        case 'design_studio_restore': return host.restore(args.name, args.version);
        case 'design_studio_type': return host.type(args.artifactType);
        case 'design_studio_system': return host.system(args.action);
        case 'design_studio_export': return host.export(args.format);
        case 'design_studio_asset': return { assets: [] };
        case 'design_studio_comments': return host.comments();
        case 'design_studio_resolve': return host.resolve(args.id);
        default: throw new Error(`Unexpected ${command}`);
      }
    };
    const studio = mountDesignStudio(document.querySelector('#studio') as HTMLElement, {
      call,
      notify: (text: string) => { w.__studio.notes.push(text); },
      context: () => ({ projectId: 'project-1', sessionId: 'session-1' }),
      compose: (prompt: string) => { w.__studio.composed = prompt; },
    });
    w.__studio.studio = studio;
    studio.show();
  }, granted);
}

const studio = (page: Page) => page.getByRole('region', { name: 'Design Studio', exact: true });
const tab = (page: Page, name: string) => studio(page).locator(`.ds-tabs button[data-tab="${name}"]`);
const panel = (page: Page, name: string) => studio(page).locator(`.ds-panel[data-panel="${name}"]`);
const notes = (page: Page) => page.evaluate(() => (window as any).__studio.notes as string[]);
const frame = (page: Page) => studio(page).frameLocator('.ds-sheet iframe');

test('Design Studio: open, edit, gate, critique, restore and export with the grants', async ({ page }) => {
  await mount(page, true);

  // The studio and its artboards are what the subsystem listed. Nothing is open until one is
  // picked, so the first board is chosen by hand.
  await expect(studio(page).locator('.ds-board')).toHaveCount(2);
  await studio(page).locator('.ds-board[data-board="home.html"]').click();
  await expect(frame(page).getByRole('heading', { name: 'Ship calmer releases' })).toBeVisible();

  // Edit the document and save: one write, one version.
  await tab(page, 'document').click();
  const area = panel(page, 'document').locator('textarea');
  await expect(area).toHaveValue(/Ship calmer releases/);
  await area.fill('<h1>Ship calmer releases, faster</h1><p>Orbit watches every deploy.</p>');
  await panel(page, 'document').getByRole('button', { name: 'Save' }).click();
  await expect.poll(() => notes(page)).toContain('Saved home.html as version 3');
  await expect(frame(page).getByRole('heading', { name: 'Ship calmer releases, faster' })).toBeVisible();

  // The gate reports what the browser measured, not a guess.
  await tab(page, 'gate').click();
  await studio(page).locator('[data-ds="gate"]').click();
  await expect(studio(page).locator('.ds-verdict')).toContainText('PASS');
  await expect(panel(page, 'gate').locator('.ds-ok')).toContainText('Measured at 1280, 390 px');

  // The critic's review, with its must-fix issue, on the same panel.
  await studio(page).locator('[data-ds="critic"]').click();
  await expect(studio(page).locator('.ds-critique')).toContainText('FIX');
  await expect(studio(page).locator('.ds-critique')).toContainText('Two focal points');
  await expect(studio(page).locator('.ds-critique')).toContainText('cheap-mini');

  // Versions: the save is on the list, and restoring v1 comes back as a new one.
  await tab(page, 'versions').click();
  await expect(panel(page, 'versions').locator('.ds-versions li')).toHaveCount(3);
  await panel(page, 'versions').locator('[data-restore="1"]').click();
  await expect(panel(page, 'versions').locator('.ds-versions li')).toHaveCount(4);
  await expect(panel(page, 'versions').locator('.ds-versions li').first()).toContainText('restore');

  // Export a PDF: the picture-bearing format, which this host can now take.
  await tab(page, 'export').click();
  await studio(page).locator('[data-ds="format"]').selectOption('pdf');
  await studio(page).locator('[data-ds="export"]').click();
  await expect(studio(page).locator('[data-export-note]')).toContainText('pdf → .pantheon/design/export/clinic.pdf');
  await expect(studio(page).locator('[data-export-note]')).toContainText('40960 bytes');
});

test('Design Studio: without the grants it names the gaps and keeps working', async ({ page }) => {
  await mount(page, false);

  // Permitted work first: the artboard is readable and the editor saves.
  await studio(page).locator('.ds-board[data-board="home.html"]').click();
  await expect(frame(page).getByRole('heading', { name: 'Ship calmer releases' })).toBeVisible();
  await tab(page, 'document').click();
  await panel(page, 'document').locator('textarea').fill('<h1>Ship calmer releases</h1><p>Edited without a browser.</p>');
  await panel(page, 'document').getByRole('button', { name: 'Save' }).click();
  await expect.poll(() => notes(page)).toContain('Saved home.html as version 3');

  // The gate says what it could not measure, as a finding, not a pass.
  await tab(page, 'gate').click();
  await studio(page).locator('[data-ds="gate"]').click();
  await expect(panel(page, 'gate')).toContainText('render-unverified');
  await expect(panel(page, 'gate')).toContainText('this host has no browser backend configured');

  // The critic says why no review ran.
  await studio(page).locator('[data-ds="critic"]').click();
  await expect(panel(page, 'gate')).toContainText('DESIGN_NO_CRITIC');

  // PDF and PPTX refuse by name; the formats that need no picture still work.
  await tab(page, 'export').click();
  await studio(page).locator('[data-ds="format"]').selectOption('pdf');
  await studio(page).locator('[data-ds="export"]').click();
  await expect(studio(page).locator('[data-export-note]')).toContainText('DESIGN_EXPORT_UNAVAILABLE');
  await studio(page).locator('[data-ds="format"]').selectOption('zip');
  await studio(page).locator('[data-ds="export"]').click();
  await expect(studio(page).locator('[data-export-note]')).toContainText('zip →');
});
