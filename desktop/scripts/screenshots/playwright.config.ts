import { defineConfig } from '@playwright/test';

// README screenshots: the browser preview with showcase data, captured at 2x and framed.
// Run with `npm run screenshots`; images land in docs/screenshots/.
// As in the main config: the system Chrome only lives at a fixed path on Linux and macOS;
// elsewhere leave it to the Chromium Playwright installed.
const chrome = process.env.PANTHEON_TEST_CHROME
  ?? (process.platform === 'darwin' ? '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome'
    : process.platform === 'linux' ? '/usr/bin/google-chrome-stable' : undefined);
export default defineConfig({
  testDir: '.',
  testMatch: ['capture.spec.ts'],
  timeout: 60_000,
  workers: 1,
  reporter: 'list',
  outputDir: '/tmp/pantheon-screenshots/results',
  use: {
    baseURL: 'http://127.0.0.1:1433',
    viewport: { width: 1512, height: 945 },
    deviceScaleFactor: 2,
    launchOptions: { executablePath: chrome },
    reducedMotion: 'no-preference',
  },
  webServer: { command: 'npx vite --host 127.0.0.1 --port 1433 --strictPort', cwd: '../..', url: 'http://127.0.0.1:1433', reuseExistingServer: false, timeout: 60_000 },
});
