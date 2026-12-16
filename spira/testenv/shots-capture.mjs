// Viewport captures of the pages named in SHOTS_PAGES ("slug=/path" words) at each of
// SHOTS_WIDTHS (W, SHOTS_HEIGHT high, or WxH), written to SHOTS_OUT as <slug>-<entry>.png at SHOTS_SCALE
// device pixels per CSS pixel. With SHOTS_THEMES, once per theme as <slug>-<entry>-<theme>.png,
// the theme stored under localStorage[SHOTS_THEME_KEY] before the page loads. A page that fails
// to capture exits non-zero naming it.
// With SHOTS_STEPS, a JSON list of {action, locator, text}, each step acts on the one element its
// locator matches, in order, before the capture; a step that cannot is a failed capture.
// With SHOTS_SOURCE_PAGE, that one page of the tree at SHOTS_SOURCE_DIR is served and captured
// instead. SHOTS_OUT/unserved lists each request the tree did not answer at its own path.
import { readdirSync } from 'node:fs';
import { readFile, stat, writeFile } from 'node:fs/promises';
import { createServer } from 'node:http';
import { dirname, extname, join, relative, sep } from 'node:path';
import { chromium } from 'playwright';

const source = process.env.SHOTS_SOURCE_PAGE;
const unserved = new Set();
const TYPES = {
  '.html': 'text/html; charset=utf-8', '.htm': 'text/html; charset=utf-8',
  '.css': 'text/css', '.js': 'text/javascript', '.mjs': 'text/javascript',
  '.json': 'application/json', '.svg': 'image/svg+xml', '.png': 'image/png',
  '.jpg': 'image/jpeg', '.jpeg': 'image/jpeg', '.gif': 'image/gif', '.webp': 'image/webp',
  '.woff': 'font/woff', '.woff2': 'font/woff2', '.ttf': 'font/ttf', '.otf': 'font/otf',
};

const isFile = (path) => stat(path).then((s) => s.isFile(), () => false);

// A source page names the app's own assets from the server root ("/static/…"), which the tree
// holds further down. Such a request, outside the page's own folder, takes the one file whose path
// ends with it, and is listed. A missing file beside the page is never replaced by another.
async function find(root, files, path, folder) {
  const direct = join(root, path);
  if (!direct.startsWith(root + sep)) return {};
  if (await isFile(direct)) return { file: direct };
  if (direct.startsWith(folder + sep)) return {};
  const under = files.filter((f) => f.endsWith(join(sep, path)));
  return under.length === 1 ? { file: under[0], elsewhere: true } : {};
}

async function serveSource(root, page) {
  const folder = dirname(join(root, decodeURIComponent(page.split(/[?#]/)[0])));
  const files = readdirSync(root, { recursive: true, withFileTypes: true })
    .filter((e) => e.isFile())
    .map((e) => join(e.parentPath, e.name));
  const server = createServer(async (request, response) => {
    const path = decodeURIComponent(new URL(request.url, 'http://x').pathname);
    const { file, elsewhere } = await find(root, files, path, folder);
    if (elsewhere) unserved.add(`${path} (served from ${relative(root, file)})`);
    if (!file) {
      unserved.add(path);
      response.writeHead(404).end();
      return;
    }
    response.writeHead(200, { 'content-type': TYPES[extname(file).toLowerCase()] || 'application/octet-stream' });
    response.end(await readFile(file));
  });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  server.unref();
  return `http://127.0.0.1:${server.address().port}`;
}

const base = source
  ? await serveSource(process.env.SHOTS_SOURCE_DIR, source.slice(source.indexOf('=') + 1))
  : process.env.SHOTS_BASE_URL;
const out = process.env.SHOTS_OUT;
const viewports = (process.env.SHOTS_WIDTHS || '').split(',').filter(Boolean);
const defaultHeight = Number(process.env.SHOTS_HEIGHT);
const scale = Number(process.env.SHOTS_SCALE || 1);
const size = process.env.SHOTS_SIZE?.split('x').map(Number);
const themeKey = process.env.SHOTS_THEME_KEY;
const themes = (process.env.SHOTS_THEMES || '').split(',').filter(Boolean);
const steps = JSON.parse(process.env.SHOTS_STEPS || '[]');
const pages = (source || process.env.SHOTS_PAGES || '').split(/\s+/).filter(Boolean).map((p) => p.split(/=(.*)/s));
if (!base || !out || !viewports.length || !defaultHeight || !pages.length) {
  console.error('shots-capture: SHOTS_BASE_URL, SHOTS_OUT, SHOTS_WIDTHS, SHOTS_HEIGHT and SHOTS_PAGES are required');
  process.exit(2);
}

if (themes.length && !themeKey) {
  console.error('shots-capture: SHOTS_THEMES needs SHOTS_THEME_KEY');
  process.exit(2);
}

const browser = await chromium.launch();

// A viewport rounded up to whole CSS pixels overshoots SHOTS_SIZE by under scale + 1 pixels; only
// that excess is cut. Any other mismatch is left for the caller to refuse.
async function cropped(png) {
  const [w, h] = size;
  const spare = (taken, wanted) => taken >= wanted && taken - wanted <= Math.ceil(scale);
  const [tw, th] = [png.readUInt32BE(16), png.readUInt32BE(20)];
  if ((tw === w && th === h) || !spare(tw, w) || !spare(th, h)) return png;
  const page = await browser.newPage();
  const url = await page.evaluate(async ([data, w, h]) => {
    const image = new Image();
    image.src = `data:image/png;base64,${data}`;
    await image.decode();
    const canvas = Object.assign(document.createElement('canvas'), { width: w, height: h });
    canvas.getContext('2d').drawImage(image, 0, 0);
    return canvas.toDataURL('image/png');
  }, [png.toString('base64'), w, h]);
  await page.close();
  return Buffer.from(url.split(',')[1], 'base64');
}

const ACTIONS = {
  click: (element) => element.click({ timeout: 10000 }),
  hover: (element) => element.hover({ timeout: 10000 }),
  scroll: (element) => element.scrollIntoViewIfNeeded({ timeout: 10000 }),
  // Keys sent to an element that cannot hold focus go nowhere and throw nothing.
  type: async (element, text) => {
    await element.focus({ timeout: 10000 });
    if (!(await element.evaluate((e) => e.matches(':focus') && !e.readOnly))) {
      throw new Error('the element takes no typed text');
    }
    await element.pressSequentially(text, { timeout: 10000 });
  },
};

// waitForLoadState alone returns at once for a navigation that already went idle, so the requests a
// step starts are counted here: idle is 500 ms in a row with none outstanding.
async function settle(page, outstanding) {
  for (let tick = 0, quiet = 0; quiet < 5; tick++) {
    if (tick === 300) throw new Error('the page did not settle within 30 s');
    await page.waitForTimeout(100);
    quiet = outstanding.size ? 0 : quiet + 1;
  }
  await page.waitForLoadState('networkidle');
}

async function act(page, outstanding) {
  for (const [n, { action, locator, text }] of steps.entries()) {
    const step = `step ${n + 1}, ${action}: locator ${locator}`;
    try {
      const element = page.locator(locator);
      // A page may draw the element after it went idle; absence is settled by the count.
      await element.first().waitFor({ state: 'attached', timeout: 5000 }).catch(() => {});
      const found = await element.count();
      if (found !== 1) {
        const pick = found > 1 ? '; add ">> nth=<k>" to pick one' : '';
        throw new Error(`matched ${found} elements${pick}`);
      }
      await ACTIONS[action](element, text);
      await settle(page, outstanding);
    } catch (e) {
      // One line, so the step survives the tail of the log that reports it.
      const why = e.message.replace(/\x1b\[[0-9;]*m/g, '').trim().replace(/\s*\n\s*/g, ' ');
      throw new Error(`${step}: ${why.slice(0, 600)}`);
    }
  }
}

let failed = 0;
for (const [slug, path] of pages) {
  for (const viewport of viewports) {
    for (const theme of themes.length ? themes : [null]) {
      const name = theme ? `${slug}-${viewport}-${theme}` : `${slug}-${viewport}`;
      try {
        const [width, height = defaultHeight] = viewport.split('x').map(Number);
        const url = new URL(path, base);
        // Seeded storage, not an init script: that would overwrite the page's own later writes.
        const storageState = theme
          ? { cookies: [], origins: [{ origin: url.origin, localStorage: [{ name: themeKey, value: theme }] }] }
          : undefined;
        const page = await browser.newPage({ viewport: { width, height }, deviceScaleFactor: scale, storageState });
        const outstanding = new Set();
        if (steps.length) {
          page.on('request', (r) => outstanding.add(r));
          page.on('requestfinished', (r) => outstanding.delete(r));
          page.on('requestfailed', (r) => outstanding.delete(r));
        }
        const answer = await page.goto(url.href, { waitUntil: 'networkidle' });
        if (source && !answer.ok()) throw new Error(`the source page answered ${answer.status()}`);
        await act(page, outstanding);
        // A transition a step started is finished, not caught halfway.
        const animations = steps.length ? 'disabled' : 'allow';
        const png = await page.screenshot({ fullPage: false, animations });
        await page.close();
        await writeFile(`${out}/${name}.png`, size ? await cropped(png) : png);
      } catch (e) {
        failed++;
        console.error(`shots-capture: ${path} at ${viewport}${theme ? ` in ${theme}` : 'px'}: ${e.message}`);
      }
    }
  }
}
await browser.close();
if (source) await writeFile(`${out}/unserved`, [...unserved].sort().map((p) => `${p}\n`).join(''));
process.exit(failed ? 1 : 0);
