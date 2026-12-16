// Viewport captures of the pages named in SHOTS_PAGES ("slug=/path" words) at each of
// SHOTS_WIDTHS (W, SHOTS_HEIGHT high, or WxH), written to SHOTS_OUT as <slug>-<entry>.png at SHOTS_SCALE
// device pixels per CSS pixel. With SHOTS_THEMES, once per theme as <slug>-<entry>-<theme>.png,
// the theme stored under localStorage[SHOTS_THEME_KEY] before the page loads. A page that fails
// to capture exits non-zero naming it.
import { writeFile } from 'node:fs/promises';
import { chromium } from 'playwright';

const base = process.env.SHOTS_BASE_URL;
const out = process.env.SHOTS_OUT;
const viewports = (process.env.SHOTS_WIDTHS || '').split(',').filter(Boolean);
const defaultHeight = Number(process.env.SHOTS_HEIGHT);
const scale = Number(process.env.SHOTS_SCALE || 1);
const size = process.env.SHOTS_SIZE?.split('x').map(Number);
const themeKey = process.env.SHOTS_THEME_KEY;
const themes = (process.env.SHOTS_THEMES || '').split(',').filter(Boolean);
const pages = (process.env.SHOTS_PAGES || '').split(/\s+/).filter(Boolean).map((p) => p.split(/=(.*)/s));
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
        await page.goto(url.href, { waitUntil: 'networkidle' });
        const png = await page.screenshot({ fullPage: false });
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
process.exit(failed ? 1 : 0);
