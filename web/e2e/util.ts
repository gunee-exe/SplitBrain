import type { Page } from '@playwright/test';
import type { Scenario } from '../src/types';

export async function ready(page: Page, path: string) {
  page.on('pageerror', (e) => { throw e; });
  await page.goto(`/${path}`);
  await page.waitForSelector('html[data-ready]');
}
export const seedOf = async (page: Page) => (await page.locator('#status').textContent())!.match(/Seed (\d+)/)![1];
export const scenarioIn = (page: Page): Promise<Scenario> => page.evaluate(() =>
  JSON.parse(atob(new URLSearchParams(location.hash.slice(1)).get('s')!.replace(/-/g, '+').replace(/_/g, '/'))) as Scenario);
export const link = (s: Scenario) => `#s=${Buffer.from(JSON.stringify(s)).toString('base64url')}`;
