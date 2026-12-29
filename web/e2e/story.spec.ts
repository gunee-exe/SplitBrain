import { expect, test } from '@playwright/test';
import { ready, seedOf } from './util';

test('hunt, shrink, replay, share', async ({ page, context }) => {
  await context.grantPermissions(['clipboard-read', 'clipboard-write']);
  await ready(page, '?mock');
  await expect(page.locator('#mock')).toBeVisible();
  await page.click('#hunt');
  await expect(page.locator('#title')).toHaveText(/Shrinking/, { timeout: 60_000 });
  await expect(page.locator('#replay')).toBeVisible({ timeout: 60_000 });
  const faults = page.locator('#ledger tr').first().locator('td');
  expect(Number(await faults.nth(1).textContent())).toBeLessThan(Number(await faults.nth(0).textContent()));
  await expect(page.locator('#culprits button').first()).toBeVisible();

  // Playing stops at the moment it goes wrong.
  const moment = await page.locator('#now').textContent();
  await page.selectOption('#speed', '1');
  await page.click('#replay');
  await expect(page.locator('#play')).toHaveText('Pause');
  await expect(page.locator('#play')).toHaveText('Play', { timeout: 30_000 });
  await expect(page.locator('#now')).toHaveText(moment!);

  // The link alone brings back the same run at the same moment.
  await page.click('#copy');
  const url = await page.evaluate(() => navigator.clipboard.readText());
  const status = await page.locator('#status').textContent(), trace = status!.match(/trace \w+/)![0];
  const other = await context.newPage();
  await other.goto(url);
  await expect(other.locator('#status')).toContainText(trace);
  await expect(other.locator('#now')).toHaveText(moment!);
  expect(await other.locator('html').evaluate((e) => e.scrollWidth <= innerWidth)).toBe(true);
});

test('the correct engine reports what it did not find', async ({ page }) => {
  await ready(page, '?mock');
  await page.evaluate(() => { const s = document.querySelector<HTMLSelectElement>('#bug-select')!; s.value = ''; s.dispatchEvent(new Event('change')); });
  await expect(page.locator('#title')).toHaveText('This cluster is correct');
  const shown = await seedOf(page);
  await page.click('#hunt');
  await expect(page.locator('#tried')).not.toHaveText('0');
  await page.waitForTimeout(300);
  await page.click('#hunt');
  await expect(page.locator('#title')).toHaveText(/^No violation in [\d,]+ seeds$/);
  await expect(page.locator('#body')).toContainText('evidence, not proof');
  expect(await seedOf(page)).toBe(shown);
});
