// Runs in the pinned Playwright image. stdin: the one-time login URL, then the authorization URL.
// SITE_LOGIN_URL is the site's own sign-in page; RETRIES and RETRY_PAUSE_MS bound waiting out a 502/503.
// stdout: the client's redirect URL. ID_ORIGIN is the identity provider's origin, so a redirect
// back to it is never mistaken for the client's callback.
import { createRequire } from 'node:module';
import readline from 'node:readline';
const { chromium } = createRequire(import.meta.url)(process.env.PLAYWRIGHT_MODULE);

const lines = [];
for await (const l of readline.createInterface({ input: process.stdin })) { lines.push(l.trim()); if (lines.length === 2) break; }
const [loginUrl, authUrl] = lines;
const mask = (u) => String(u).replace(/[A-Za-z0-9_\-]{12,}/g, '<x>');
const log = (m) => process.stderr.write(m + '\n');
const isCallback = (u) => /^http:\/\/(localhost|127\.0\.0\.1)[:/]/.test(u) || (/[?&]code=/.test(u) && !u.startsWith(process.env.ID_ORIGIN));

const b = await chromium.launch();
const p = await (await b.newContext()).newPage();

// The status of the last page navigated to: a deploy that restarts a server answers 502 or 503.
let status = 0;
p.on('response', (r) => { if (r.request().isNavigationRequest() && r.frame() === p.mainFrame()) status = r.status(); });
const busy = () => status === 502 || status === 503;
let retries = Number(process.env.RETRIES);
async function retrying(step) {
	for (;;) {
		status = 0;
		await step();
		if (!busy()) return;
		if (retries-- <= 0) {
			log(`the server still answered ${status} at ${mask(new URL(p.url()).pathname)}`);
			await b.close();
			process.exit(1);
		}
		await p.waitForTimeout(Number(process.env.RETRY_PAUSE_MS));
	}
}
const click = async (name) => {
	const btn = p.getByRole('button', { name });
	if (!(await btn.count())) return;
	log(`clicking "${(await btn.first().innerText()).trim()}"`);
	await btn.first().click().catch(() => {});
};
const consent = /authorize|allow|approve|continue|sign in|accept/i;

await retrying(async () => {
	await p.goto(loginUrl);
	await p.waitForTimeout(2500);
	const submit = p.getByRole('button', { name: /submit|sign in|continue/i });
	if (await submit.count()) await submit.first().click();
	await p.waitForTimeout(3000);
});
log(`after login: ${mask(new URL(p.url()).pathname)}`);

// The site learns which account a subject is only at a sign-in of its own.
const site = new URL(process.env.SITE_LOGIN_URL);
const atSite = () => { const at = new URL(p.url()); return at.origin === site.origin && at.pathname !== site.pathname; };
await retrying(async () => {
	const page = await p.goto(site.href).catch(() => null);
	if (page?.status() === 404) return log('the site has no sign-in page');
	for (let i = 0; i < 20 && !busy(); i++) {
		await p.waitForTimeout(1000);
		if (atSite()) break;
		await click(consent);
	}
	log(`after site sign-in: ${mask(new URL(p.url()).pathname)}`);
});

let redirect = null;
p.on('request', (r) => { if (!redirect && r.isNavigationRequest() && isCallback(r.url())) redirect = r.url(); });
await retrying(async () => {
	await p.goto(authUrl).catch(() => {});
	for (let i = 0; i < 20 && !redirect && !busy(); i++) {
		await p.waitForTimeout(1000);
		if (!redirect) await click(consent);
	}
});
await b.close();
if (!redirect) { log(`no redirect captured; page ${mask(p.url())}`); process.exit(1); }
log(`redirect captured: ${mask(redirect)}`);
process.stdout.write(redirect + '\n');
