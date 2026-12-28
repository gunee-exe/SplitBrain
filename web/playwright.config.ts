import { existsSync } from 'node:fs';
import { defineConfig, devices } from '@playwright/test';

const chromium = '/opt/pw-browsers/chromium';
export default defineConfig({
  testDir: 'e2e',
  timeout: 90_000,
  reporter: 'list',
  use: {
    baseURL: 'http://localhost:4319',
    trace: 'off',
    launchOptions: existsSync(chromium) ? { executablePath: chromium } : {},
  },
  projects: [
    { name: 'desktop', use: { ...devices['Desktop Chrome'], viewport: { width: 1440, height: 900 } } },
    { name: 'phone', use: { ...devices['Desktop Chrome'], viewport: { width: 390, height: 844 }, hasTouch: true }, testMatch: /story/ },
  ],
  webServer: {
    command: 'npm run build && npm run build:single && npx vite preview --port 4319 --strictPort',
    env: { SB_NO_WASM: '1' },
    url: 'http://localhost:4319',
    timeout: 60_000,
    reuseExistingServer: false,
  },
});
