import { preview } from './bridge';
import { icon } from './dom';
import { appUpdates, describeUpdate } from './app-updates';

/** Public project links. Opening one is user-initiated; only the update check runs on its own. */
export const PROJECT_LINKS = {
  repository: 'https://github.com/k1ng0mar/pantheon',
  issues: 'https://github.com/k1ng0mar/pantheon/issues',
  releases: 'https://github.com/k1ng0mar/pantheon/releases',
  license: 'https://github.com/k1ng0mar/pantheon/blob/master/desktop/LICENSE',
  // Required by the inherited PandaCode License: a public fork must credit
  // PandaCode with a link its users can readily see (here, the About screen).
  upstream: 'https://github.com/aicodeking/pandacode',
} as const;

const link = (label: string, url: string) =>
  `<button type="button" class="secondary-button" data-action="open-url" data-url="${url}">${label}${icon('forward')}</button>`;

/** The About group: app version, license, updates from GitHub Releases, and links. */
export function aboutSettingsHtml(): string {
  return `<div class="settings-group settings-about" aria-labelledby="settings-about-heading">
    <div class="setting-row"><div><strong id="settings-about-heading">About Pantheon</strong><small class="settings-about-version">Version … · Pantheon desktop</small></div></div>
    <div class="setting-row"><div><strong>License</strong><small>PandaCode License: MIT with an attribution requirement. No telemetry. An account exists only if you sign in to Pantheon Connect.</small></div>${link('Pantheon License', PROJECT_LINKS.license)}</div>
    <div class="setting-row"><div><strong>Attribution</strong><small>This is a fork of PandaCode.</small></div>${link('PandaCode', PROJECT_LINKS.upstream)}</div>
    <div class="setting-row settings-updates"><div><strong>Updates</strong><small class="settings-update-status" aria-live="polite">Checks GitHub Releases automatically.</small></div><div class="settings-row-actions"><button type="button" class="secondary-button settings-update-action" hidden></button>${link('Releases', PROJECT_LINKS.releases)}</div></div>
    <div class="setting-row settings-updates-auto"><div><strong>Install updates automatically</strong><small>Downloads in the background and restarts when no agent is working.</small></div><input type="checkbox" class="settings-switch" data-update-automatic aria-label="Install updates automatically"></div>
    <div class="setting-row"><div><strong>Source code</strong><small>Report bugs and follow development.</small></div><div class="settings-row-actions">${link('GitHub repository', PROJECT_LINKS.repository)}${link('Issues', PROJECT_LINKS.issues)}</div></div>
  </div>`;
}

/** Reads the bundle version from Tauri; the browser preview has no app bundle. */
async function appVersion(): Promise<string> {
  if (preview) return 'Preview';
  return (await import('@tauri-apps/api/app')).getVersion();
}

export function mountAboutSettings(host: HTMLElement): () => void {
  const version = host.querySelector<HTMLElement>('.settings-about-version');
  let disposed = false;
  const cleanupUpdates = mountUpdates(host);
  if (version) {
    appVersion()
      .then(value => { if (!disposed) version.textContent = `Version ${value} · Pantheon desktop`; })
      .catch(() => { if (!disposed) version.textContent = 'Version unavailable · Pantheon desktop'; });
  }
  return () => { disposed = true; cleanupUpdates(); };
}

/** The Updates rows follow the updater: status, Check now / Restart now, and the automatic switch. */
function mountUpdates(host: HTMLElement): () => void {
  const updates = appUpdates();
  const status = host.querySelector<HTMLElement>('.settings-update-status')!;
  const action = host.querySelector<HTMLButtonElement>('.settings-update-action')!;
  const auto = host.querySelector<HTMLInputElement>('[data-update-automatic]')!;
  if (!updates?.supported) {
    status.textContent = describeUpdate({ kind: 'off' }, false);
    host.querySelector<HTMLElement>('.settings-updates-auto')?.remove();
    return () => {};
  }
  const paint = () => {
    const state = updates.state;
    status.textContent = describeUpdate(state, updates.automatic);
    auto.checked = updates.automatic;
    const restartable = state.kind === 'ready' || state.kind === 'available';
    action.hidden = state.kind === 'downloading' || state.kind === 'installing';
    action.disabled = state.kind === 'checking';
    action.textContent = restartable ? (state.kind === 'ready' ? 'Restart now' : 'Install') : 'Check now';
  };
  const click = () => { void (updates.state.kind === 'ready' || updates.state.kind === 'available' ? updates.restart() : updates.check()); };
  const change = () => updates.setAutomatic(auto.checked);
  action.addEventListener('click', click);
  auto.addEventListener('change', change);
  const unsubscribe = updates.subscribe(paint);
  paint();
  return () => { unsubscribe(); action.removeEventListener('click', click); auto.removeEventListener('change', change); };
}
