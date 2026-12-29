// Renders the pictures in the README from the real page and the real engine:
//   docs/media/hero.png, docs/media/hero-dark.png   a shrunk failure
//   docs/media/hunt.webp                            hunt -> shrink -> play, looping
//
//   scripts/build-wasm.sh && (cd web && npm ci && npm run build) && node scripts/media.mjs [bug]
//
// Needs ffmpeg with libwebp, and a Chromium: the one of `npx playwright install chromium`, or
// the path in $CHROMIUM. Everything comes from a hunt, so new engines give new pictures.
import { execFileSync } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, statSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:http';
import { createRequire } from 'node:module';
import { tmpdir } from 'node:os';
import { extname, join, normalize } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = fileURLToPath(new URL('..', import.meta.url));
const { chromium } = createRequire(join(root, 'web/package.json'))('@playwright/test');
const dist = join(root, 'web/dist'), media = join(root, 'docs/media'), bug = process.argv[2] ?? 'forget-vote';
if (!existsSync(join(dist, 'splitbrain.wasm'))) throw new Error('web/dist has no engine: run scripts/build-wasm.sh and npm run build in web/ first');
mkdirSync(media, { recursive: true });

const types = { '.html': 'text/html', '.js': 'text/javascript', '.css': 'text/css', '.wasm': 'application/wasm', '.woff2': 'font/woff2' };
const server = createServer((q, r) => {
  const path = normalize(new URL(q.url, 'http://x').pathname), file = join(dist, path === '/' ? 'index.html' : path);
  if (!file.startsWith(dist) || !existsSync(file)) return r.writeHead(404).end();
  r.writeHead(200, { 'content-type': types[extname(file)] ?? 'application/octet-stream' }).end(readFileSync(file));
}).listen(0);
const url = `http://localhost:${server.address().port}/`;
const executablePath = process.env.CHROMIUM ?? (existsSync('/opt/pw-browsers/chromium') ? '/opt/pw-browsers/chromium' : undefined);
const browser = await chromium.launch({ executablePath });

async function open(options) {
  const page = await (await browser.newContext(options)).newPage();
  await page.goto(url);
  await page.waitForSelector('html[data-ready]');
  await page.click(`[data-bug="${bug}"]`);
  await page.waitForFunction(() => /went fine/.test(document.querySelector('#title').textContent));
  return page;
}
const result = (page) => page.waitForSelector('#replay', { timeout: 120_000 });
const size = (file) => `${file}: ${Math.round(statSync(file).size / 1024)} KB`;

async function hero(colorScheme, name) {
  const page = await open({ viewport: { width: 1440, height: 900 }, deviceScaleFactor: 2, colorScheme });
  await page.click('#hunt');
  await result(page);
  await page.waitForTimeout(1200); // the zoom onto the failure
  await page.mouse.move(0, 0);
  await page.screenshot({ path: join(media, name) });
  console.log(size(join(media, name)));
  await page.close();
}

/** The browser sends a frame whenever the picture changes; ffmpeg gets each with its duration. */
async function film() {
  const frames = mkdtempSync(join(tmpdir(), 'splitbrain-media-')), shots = [];
  const page = await open({ viewport: { width: 1280, height: 800 }, colorScheme: 'light' });
  const cdp = await page.context().newCDPSession(page);
  cdp.on('Page.screencastFrame', ({ data, sessionId, metadata }) => {
    const file = join(frames, `${String(shots.length).padStart(5, '0')}.jpg`);
    writeFileSync(file, Buffer.from(data, 'base64'));
    shots.push({ file, t: metadata.timestamp });
    void cdp.send('Page.screencastFrameAck', { sessionId });
  });
  await cdp.send('Page.startScreencast', { format: 'jpeg', quality: 95, everyNthFrame: 1 });
  await page.waitForTimeout(1500);
  await page.click('#hunt');
  await result(page);
  await page.waitForTimeout(1800);
  await page.click('#replay');
  await page.waitForFunction(() => document.querySelector('#play').textContent.includes('Play'), null, { timeout: 120_000 });
  await page.waitForTimeout(300);
  await cdp.send('Page.stopScreencast');
  // The screencast may still owe us the final picture, the one the loop rests on.
  const end = join(frames, 'end.jpg');
  await page.screenshot({ path: end, type: 'jpeg', quality: 95 });
  shots.push({ file: end, t: shots.at(-1).t + 0.1 });
  await page.close();

  const list = join(frames, 'list.txt'), out = join(media, 'hunt.webp');
  const line = ({ file }, seconds) => `file '${file}'\nduration ${seconds.toFixed(3)}\n`;
  const last = shots.at(-1);
  writeFileSync(list, shots.map((s, i) => line(s, i + 1 < shots.length ? Math.max(0.001, shots[i + 1].t - s.t) : 3)).join('') + `file '${last.file}'\n`);
  execFileSync('ffmpeg', ['-v', 'error', '-y', '-f', 'concat', '-safe', '0', '-i', list, '-vf', 'fps=12,scale=1100:-1:flags=lanczos',
    '-c:v', 'libwebp_anim', '-loop', '0', '-q:v', '72', '-compression_level', '6', out], { stdio: 'inherit' });
  rmSync(frames, { recursive: true });
  console.log(`${size(out)}, ${(last.t - shots[0].t + 3).toFixed(1)} s from ${shots.length} frames`);
  if (statSync(out).size > 4 * 1024 * 1024) throw new Error('hunt.webp is over 4 MB: try a bug with a shorter shrink');
}

try {
  await hero('light', 'hero.png');
  await hero('dark', 'hero-dark.png');
  await film();
} finally {
  await browser.close();
  server.close();
}
