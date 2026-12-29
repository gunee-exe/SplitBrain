import { existsSync, readFileSync } from 'node:fs';
import { createServer } from 'node:http';
import { expect, test, type Page } from '@playwright/test';
import { scenario } from '../test/helpers';
import { link, ready, scenarioIn } from './util';

async function drag(page: Page, a: [number, number], b: [number, number]) {
  const box = (await page.locator('#over').boundingBox())!;
  await page.mouse.move(box.x + a[0] * box.width, box.y + a[1] * box.height);
  await page.mouse.down();
  await page.mouse.move(box.x + b[0] * box.width, box.y + b[1] * box.height, { steps: 6 });
  await page.mouse.up();
}

test('faults can be drawn, moved, edited, deleted and undone', async ({ page }) => {
  await ready(page, `?mock${link(scenario({ clients: 2, ops_per_client: 10, horizon_ms: 1500 }))}`);
  await page.click('[data-kind=partition]');
  await expect(page.locator('#hint')).toBeVisible();
  await drag(page, [0.3, 0.6], [0.5, 0.85]); // over the last two of three nodes
  await expect(page.locator('.fault')).toHaveCount(1);
  const f = (await scenarioIn(page)).faults[0]!;
  expect(f).toMatchObject({ kind: 'partition', group: [2, 3] });
  expect(f.dur_us).toBeGreaterThan(200_000);

  await page.click('[data-kind=crash]');
  await drag(page, [0.6, 0.4], [0.7, 0.4]);
  await expect(page.locator('.fault')).toHaveCount(2);
  const crash = (await scenarioIn(page)).faults[1]!;
  expect(crash).toMatchObject({ kind: 'crash', node: 1 });

  // Its form has the exact values.
  const start = page.locator('.fault[data-on] input[type=number]').first();
  await start.fill('123');
  await start.press('Tab');
  await expect.poll(async () => (await scenarioIn(page)).faults[0]).toMatchObject({ kind: 'crash', at_us: 123_000, dur_us: crash.dur_us });

  await page.locator('#over').focus();
  await page.keyboard.press('Delete');
  await expect(page.locator('.fault')).toHaveCount(1);
  await page.keyboard.press('Control+z');
  await expect(page.locator('.fault')).toHaveCount(2);
});

test('keyboard steps, seeks and switches to the text view', async ({ page }) => {
  await ready(page, '?mock');
  await page.locator('#over').focus();
  await page.keyboard.press('Home');
  await page.keyboard.press('Shift+ArrowRight');
  const a = await page.locator('#now').textContent();
  expect(a).not.toBe('0');
  await page.keyboard.press('ArrowRight');
  expect(await page.locator('#now').textContent()).not.toBe(a);
  await page.click('#tab-events');
  await expect(page.locator('.event[aria-current]')).toHaveCount(1);
  await page.keyboard.press('ArrowLeft');
  await expect(page.locator('#tab-faults')).toHaveAttribute('aria-selected', 'true');
});

test('a broken link says so', async ({ page }) => {
  await ready(page, '?mock#s=eyJzZWVkIjoiMSJ9');
  await expect(page.locator('#title')).toHaveText('That did not work');
  await expect(page.locator('#body')).toContainText('nodes');
});

test('without an engine the page says so and shows no invented data', async ({ page }) => {
  await page.route('**/splitbrain.wasm', (r) => r.fulfill({ status: 404 }));
  await page.goto('/');
  await expect(page.locator('#body')).toContainText('splitbrain.wasm');
  await expect(page.locator('#mock')).toBeHidden();
});

test('stays fluid with 50,000 events', async ({ page }) => {
  await ready(page, `?mock${link(scenario({ nodes: 7, clients: 4, ops_per_client: 60, horizon_ms: 90_000 }))}`);
  const events = Number((await page.locator('#status').textContent())!.match(/([\d,]+) events/)![1]!.replace(/,/g, ''));
  expect(events).toBeGreaterThan(50_000);
  const box = (await page.locator('#over').boundingBox())!;
  await page.mouse.move(box.x + 700, box.y + 200);
  // Zoom and pan on every frame and time the frames.
  const ms = await page.evaluate(async () => {
    const c = document.querySelector('#over')!, r = c.getBoundingClientRect(), out: number[] = [];
    let last = performance.now();
    for (let i = 0; i < 90; i++) {
      c.dispatchEvent(new WheelEvent('wheel', { deltaY: i < 45 ? -100 : 100, clientX: r.left + 700, clientY: r.top + 200, cancelable: true }));
      await new Promise(requestAnimationFrame);
      const now = performance.now();
      out.push(now - last);
      last = now;
    }
    return out.sort((a, b) => a - b);
  });
  console.log(`${events} events: median frame ${ms[45]!.toFixed(1)} ms, p95 ${ms[85]!.toFixed(1)} ms`);
  expect(ms[45]).toBeLessThan(34);
});

/** Serves the single file with no workers, no network and an opaque origin. */
async function sandboxed(page: Page, path: string, body: () => Promise<void>) {
  const html = readFileSync(new URL('../dist-single/index.html', import.meta.url));
  const csp = "sandbox allow-scripts; default-src 'none'; script-src 'unsafe-inline' 'wasm-unsafe-eval'; style-src 'unsafe-inline'; font-src data:; img-src data:; worker-src 'none'";
  const asked: string[] = [];
  const server = createServer((q, r) => { asked.push(q.url!); r.writeHead(200, { 'content-type': 'text/html', 'content-security-policy': csp }).end(html); }).listen(0);
  try {
    await page.goto(`http://localhost:${(server.address() as { port: number }).port}${path}`);
    await page.waitForSelector('html[data-ready]');
    await body();
    expect(asked).toEqual([path]);
  } finally { server.close(); }
}

test('the single file makes no requests and runs in a strict sandbox without workers', async ({ page }) => {
  await sandboxed(page, '/?mock', async () => {
    await page.click('[data-bug=""]');
    await page.click('#hunt');
    await expect(page.locator('#rate')).toContainText('1 core');
    await page.click('#hunt');
    await expect(page.locator('#title')).toHaveText(/^No violation/);
    await page.click('[data-bug=quorum-off-by-one]');
    await page.click('#hunt');
    await expect(page.locator('#replay')).toBeVisible({ timeout: 60_000 });
  });
});

const real = existsSync(new URL('../public/splitbrain.wasm', import.meta.url));
test.describe('with the real engine', () => {
  test.skip(!real, 'public/splitbrain.wasm has not been built');

  test('finds, shrinks and replays a failure', async ({ page }) => {
    await ready(page, '');
    await expect(page.locator('#mock')).toBeHidden();
    await page.click('[data-bug=forget-vote]');
    await page.click('#hunt');
    await expect(page.locator('#replay')).toBeVisible({ timeout: 80_000 });
    await expect(page.locator('#ledger')).toBeVisible();
    const trace = (await page.locator('#status').textContent())!.match(/trace \w+/)![0];
    await page.reload();
    await expect(page.locator('#status')).toContainText(trace);
  });

  test('opens on three nodes and tells the shrunk failure line by line', async ({ page }) => {
    await ready(page, '');
    expect((await scenarioIn(page)).nodes).toBeGreaterThanOrEqual(3);
    await expect(page.locator('#story')).toBeHidden();
    await page.click('#acts .main');
    await expect(page.locator('#replay')).toBeVisible({ timeout: 80_000 });
    const lines = page.locator('.beat');
    await expect(lines.last()).toHaveAttribute('data-weight', 'broken');
    await expect(lines.last()).toHaveAttribute('aria-current', 'step');

    await lines.first().click();
    await expect(lines.first()).toHaveAttribute('aria-current', 'step');
    const early = await page.locator('#now').textContent();
    await page.locator('#over').focus();
    await page.keyboard.press('f');
    await expect(page.locator('#now')).not.toHaveText(early!);
    await expect(lines.last()).toHaveAttribute('aria-current', 'step');
    await page.click('#replay');
    await expect(lines.last()).not.toHaveAttribute('aria-current', 'step');
    await expect(page.locator('#play')).toHaveText('Play', { timeout: 60_000 });
    await expect(lines.last()).toHaveAttribute('aria-current', 'step');
  });

  test('keeps score of the visitor against correct Raft', async ({ page }) => {
    await ready(page, '');
    await page.click('[data-bug=""]');
    await expect(page.locator('#title')).toHaveText('This cluster is correct');
    await page.click('#sandbox');
    await expect(page.locator('#ledger')).toContainText('You against correct Raft');
    await expect(page.locator('[data-kind=partition]')).toHaveAttribute('aria-pressed', 'true');
    await drag(page, [0.3, 0.55], [0.7, 0.85]);
    await expect(page.locator('#title')).toHaveText('Still standing');
    await expect(page.locator('#ledger')).toContainText(/runs you tried\s*1/);
    await expect(page.locator('#story')).toBeVisible();
  });

  test('a panicking node is reported with a link that reproduces it', async ({ page }) => {
    // Without workers the engine runs on the page, where the test can make it trap.
    await page.addInitScript(() => {
      delete (window as { Worker?: unknown }).Worker;
      const Real = WebAssembly.Instance;
      WebAssembly.Instance = new Proxy(Real, {
        construct(target, args: [WebAssembly.Module]) {
          const x = new target(...args).exports as unknown as { memory: WebAssembly.Memory; sb_run(p: number, n: number): number };
          return { exports: { ...x, sb_run: (p: number, n: number) => {
            if (new TextDecoder().decode(new Uint8Array(x.memory.buffer, p, n)).includes('"seed":"666"')) throw new WebAssembly.RuntimeError('unreachable');
            return x.sb_run(p, n);
          } } };
        },
      });
    });
    await ready(page, link(scenario({ seed: '666', bugs: ['skip-fsync'] })));
    await expect(page.locator('#title')).toHaveText(/panicked/);
    await expect(page.locator('#body')).toContainText('node-panic');
    expect((await scenarioIn(page)).seed).toBe('666');
    // The page lives on.
    await page.click('[data-bug=stale-read]');
    await expect(page.locator('#title')).toHaveText(/went fine/);
  });

  test('runs from the single file in a strict sandbox', async ({ page }) => {
    await sandboxed(page, '/', async () => {
      await expect(page.locator('#mock')).toBeHidden();
      await page.click('[data-bug=forget-vote]');
      await page.click('#hunt');
      await expect(page.locator('#replay')).toBeVisible({ timeout: 80_000 });
    });
  });
});
