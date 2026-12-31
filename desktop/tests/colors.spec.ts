import { expect, test, type Page } from '@playwright/test';

// The preview stores imported themes in memory.
const accent = (page: Page) => page.evaluate(() => getComputedStyle(document.documentElement).getPropertyValue('--accent').trim());
const token = (page: Page, name: string) => page.evaluate(name => getComputedStyle(document.documentElement).getPropertyValue(name).trim(), name);
// A wallpaper accent is a chosen mode (Appearance → Accent → Wallpaper), not the default, so the
// scene only reaches the palette when the saved accent is in wallpaper mode.
const pin = (page: Page, scene: string) => page.addInitScript(scene => {
  if (sessionStorage.getItem('pinned') === scene) return;
  sessionStorage.setItem('pinned', scene);
  localStorage.setItem('pantheon.wallpaperPreferences', JSON.stringify({ enabled: true, visibility: 20, blur: 0, set: 'automatic', pinned: scene }));
  // Only the first visit seeds the accent mode: the app persists palette changes after it, and a
  // visited scene must not overwrite what the test did in between (an imported VS Code theme).
  if (!localStorage.getItem('pantheon.palette')) localStorage.setItem('pantheon.palette', JSON.stringify({ accent: { mode: 'wallpaper' }, vsix: null, cache: null }));
}, scene);
async function openColors(page: Page): Promise<void> {
  await page.getByRole('button', { name: 'Settings', exact: true }).click();
  await page.getByRole('region', { name: 'Settings', exact: true }).getByRole('tab', { name: 'Appearance', exact: true }).click();
  await expect(page.locator('.vsix-list')).toHaveAttribute('aria-busy', 'false');
}

test('the accent follows the wallpaper scene, and a fixed accent overrides it', async ({ page }) => {
  await pin(page, 'wed-night');
  await page.goto('/');
  await expect(page.locator('.workspace')).toHaveAttribute('data-wallpaper', 'wed-night', { timeout: 15000 });
  await expect.poll(() => accent(page)).not.toBe('#ffd43b');
  const night = await accent(page);
  await pin(page, 'mon-afternoon');
  await page.reload();
  await expect(page.locator('.workspace')).toHaveAttribute('data-wallpaper', 'mon-afternoon', { timeout: 15000 });
  await expect.poll(() => accent(page)).not.toBe(night);
  // Text on the accent stays readable whatever the scene.
  expect(await token(page, '--on-accent')).toMatch(/^#[0-9a-f]{6}$/);
  await openColors(page);
  // Classic is a fixed accent and the app's own colours: it replaces the wallpaper accent, and the
  // swatch carries the colour the mode paints (both are the palette's, not a hard-coded hex).
  await page.getByRole('radio', { name: 'Classic', exact: true }).click();
  await expect(page.getByRole('radio', { name: 'Classic', exact: true })).toHaveAttribute('aria-checked', 'true');
  const classic = await accent(page);
  expect(classic).not.toBe(night);
  await page.getByRole('radio', { name: 'Blue', exact: true }).click();
  await expect(page.getByRole('radio', { name: 'Blue', exact: true })).toHaveAttribute('aria-checked', 'true');
  const blue = await accent(page);
  expect(blue).not.toBe(classic);
  await page.reload();
  await expect.poll(() => accent(page)).toBe(blue);
});

test('a VS Code theme recolors the app and holds still when the wallpaper changes', async ({ page }) => {
  await pin(page, 'wed-night');
  await page.goto('/');
  await expect(page.locator('.workspace')).toHaveAttribute('data-wallpaper', 'wed-night', { timeout: 15000 });
  await openColors(page);
  await page.getByRole('button', { name: 'Import .vsix…' }).click();
  await expect(page.locator('.vsix-status')).toContainText('Using Tokyo Night');
  await expect(page.locator('html')).toHaveAttribute('data-vsix', '');
  expect(await token(page, '--bg')).toBe('#1a1b26');
  expect(await token(page, '--text')).toBe('#a9b1d6');
  const tokyo = await accent(page);
  await expect(page.getByRole('radio', { name: 'Wallpaper', exact: true })).toBeDisabled();
  await expect(page.locator('.colors-note')).toBeVisible();
  // Another scene, same colors.
  await pin(page, 'mon-afternoon');
  await page.reload();
  await expect(page.locator('.workspace')).toHaveAttribute('data-wallpaper', 'mon-afternoon', { timeout: 15000 });
  await page.waitForTimeout(300);
  expect(await accent(page)).toBe(tokyo);
  expect(await token(page, '--bg')).toBe('#1a1b26');
  // Back to Pantheon's own colors. The preview keeps the imported theme in its in-memory list,
  // so the reloaded page has to import it again before it can be removed.
  await openColors(page);
  await page.getByRole('button', { name: 'Import .vsix…' }).click();
  await expect(page.locator('.vsix-status')).toContainText('Using Tokyo Night');
  await page.getByRole('button', { name: 'Remove Tokyo Night' }).click();
  await expect(page.locator('.vsix-status')).toContainText('Theme removed');
  await expect(page.locator('html')).not.toHaveAttribute('data-vsix', '');
  await expect(page.getByRole('radio', { name: /Pantheon/ })).toHaveAttribute('aria-checked', 'true');
  await expect(page.getByRole('radio', { name: 'Wallpaper', exact: true })).toBeEnabled();
});

test('the light and dark toggle leaves a VS Code theme for Pantheon\'s own palette', async ({ page }) => {
  await page.goto('/');
  await openColors(page);
  await page.getByRole('radio', { name: /GitHub Light Default/ }).click();
  await expect(page.locator('html')).toHaveAttribute('data-theme', 'light');
  expect(await token(page, '--accent')).toBe('#0969da');
  await page.getByRole('button', { name: 'Back to the workspace', exact: true }).click();
  await page.locator('[data-action="toggle-theme"]').click();
  await expect(page.locator('#toast')).toContainText('GitHub Light Default turned off');
  await expect(page.locator('html')).not.toHaveAttribute('data-vsix', '');
});

for (const theme of ['dark', 'light'] as const) {
  test(`the selected task fills with the accent over the native sidebar material in ${theme} mode`, async ({ page }) => {
    await page.emulateMedia({ colorScheme: theme });
    await page.addInitScript(value => { localStorage.setItem('pantheon.theme', value); localStorage.setItem('pantheon.wallpapers', 'false'); }, theme);
    await page.goto('/');
    const card = page.locator('#navigation .task-item.selected');
    await card.waitFor();
    await page.evaluate(() => { document.documentElement.dataset.nativeMaterial = 'vibrancy'; });
    // Vibrancy keeps the sidebar material: the selected row is the accent dim token, or the accent
    // at 24% over that material in dark mode — never a gradient.
    const fill = () => card.evaluate(el => {
      // Read the tokens from the card itself: a mode can set --accent-dim on the sidebar.
      const style = getComputedStyle(el);
      const probe = document.createElement('span');
      document.body.append(probe);
      const resolve = (value: string) => { probe.style.backgroundColor = value; return getComputedStyle(probe).backgroundColor; };
      const dim = resolve(style.getPropertyValue('--accent-dim').trim());
      const tint = resolve(`rgb(${style.getPropertyValue('--accent-rgb').trim()} / .24)`);
      probe.remove();
      return { image: style.backgroundImage, rgb: style.backgroundColor, allowed: [dim, tint] };
    });
    await expect.poll(async () => { const value = await fill(); return value.image === 'none' && value.allowed.includes(value.rgb); }).toBe(true);
  });
}
