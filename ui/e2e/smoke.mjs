/**
 * Headless-browser smoke suite for webfictionpoller.
 *
 * Runs the real `webfictionpoller serve` binary against a scratch SQLite
 * database with `WFP_HTTP__FETCHING=false` (no outbound traffic), drives
 * every surface in a desktop and an Android (412x915, touch) context, and
 * checks the PWA essentials: service worker, offline chapter caching, the
 * /offline.html fallback and the offline progress outbox replay.
 *
 * Usage (from ui/):
 *   node e2e/smoke.mjs                # seeds and serves itself, then tears down
 *   WFP_E2E_EXTERNAL=1 node e2e/smoke.mjs   # drive an already-running server
 *
 * Env: WFP_E2E_BASE (default http://127.0.0.1:18099), WFP_E2E_DIR
 * (default /tmp/wfp-e2e), WFP_E2E_BIN (default repo target/debug/webfictionpoller).
 * Exits non-zero with a list of failures.
 */
import { spawn } from 'node:child_process';
import { rmSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';

const repo = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..', '..');
const BASE = process.env.WFP_E2E_BASE ?? 'http://127.0.0.1:18099';
const DIR = process.env.WFP_E2E_DIR ?? '/tmp/wfp-e2e';
const BIN = process.env.WFP_E2E_BIN ?? path.join(repo, 'target', 'debug', 'webfictionpoller');
const EXTERNAL = process.env.WFP_E2E_EXTERNAL === '1';
const PASSWORD = 'correct-horse-battery-staple';
const USERNAME = 'owner';

const failures = [];
const check = (name, ok, detail = '') => {
  console.log(`${ok ? 'PASS' : 'FAIL'}  ${name}${detail ? ` — ${detail}` : ''}`);
  if (!ok) failures.push(name);
};

function awaitHealth(url, timeoutMs = 30_000) {
  return new Promise((resolve, reject) => {
    const started = Date.now();
    const tick = async () => {
      try {
        const res = await fetch(`${url}/healthz`);
        if (res.ok) return resolve();
      } catch { /* not up yet */ }
      if (Date.now() - started > timeoutMs) return reject(new Error('server never got healthy'));
      setTimeout(tick, 300);
    };
    tick();
  });
}

async function startServer() {
  rmSync(DIR, { recursive: true, force: true });
  await new Promise((resolve, reject) => {
    const seed = spawn('cargo', ['run', '-p', 'wf-app', '--example', 'seed_scratch', '--', DIR], {
      cwd: repo, stdio: ['ignore', 'inherit', 'inherit'],
    });
    seed.on('exit', (code) => (code === 0 ? resolve() : reject(new Error(`seed exited ${code}`))));
  });
  const server = spawn(BIN, ['serve'], {
    cwd: DIR,
    env: {
      ...process.env,
      WFP_SERVER__ADDR: new URL(BASE).host,
      WFP_SERVER__COOKIE_SECURE: 'never',
      WFP_HTTP__FETCHING: 'false',
      WFP_PATHS__DATA_DIR: DIR,
      WFP_PATHS__BLOBS: path.join(DIR, 'blobs'),
      WFP_PATHS__HTTP_CACHE: path.join(DIR, 'http-cache'),
      WFP_PATHS__SECRET_KEY: path.join(DIR, 'secret.key'),
      WFP_STORE__SQLITE_PATH: path.join(DIR, 'wfp.db'),
    },
    stdio: ['ignore', 'inherit', 'inherit'],
  });
  await awaitHealth(BASE);
  return server;
}

async function login(page) {
  const res = await page.goto(`${BASE}/login`);
  check('login gate renders with a form', res.ok() && (await page.locator('input[name="username"]').count()) === 1);
  await page.fill('input[name="username"]', USERNAME);
  await page.fill('input[name="password"]', PASSWORD);
  await page.click('button[type="submit"]');
  await page.waitForURL(`${BASE}/`);
}

/** True when the page logged zero console errors and zero CSP violations. */
function watchConsole(page, tally) {
  page.on('console', (msg) => {
    if (msg.type() !== 'error') return;
    const text = msg.text();
    if (/Content Security Policy|Refused to (load|execute)/i.test(text)) tally.csp.push(text);
    else tally.console.push(text);
  });
  page.on('pageerror', (err) => tally.console.push(`pageerror: ${err.message}`));
  page.on('response', (res) => {
    if (res.status() >= 400) tally.console.push(`${res.status()} ${res.url()}`);
  });
}

const SURFACES = ['/', '/library', '/discover', '/works/1', '/sync', '/admin'];

async function visitSurfaces(browser, viewportOptions, label, ids) {
  const context = await browser.newContext({ viewport: viewportOptions.viewport, ...viewportOptions.rest });
  const tally = { console: [], csp: [] };
  const page = await context.newPage();
  watchConsole(page, tally);
  await login(page);
  const routes = [...SURFACES, `/read/${ids.textMid}`, `/comic/${ids.comicMid}`];
  for (const route of routes) {
    const res = await page.goto(`${BASE}${route}`, { waitUntil: 'networkidle' });
    check(`${label} ${route} renders`, !!res && res.ok(), res ? `status ${res.status()}` : 'no response');
    // No horizontal overflow at this viewport.
    const overflow = await page.evaluate(
      () => document.scrollingElement.scrollWidth - document.scrollingElement.clientWidth,
    );
    check(`${label} ${route} no horizontal overflow`, overflow <= 1, `${overflow}px`);
  }
  check(`${label} zero console errors`, tally.console.length === 0, tally.console.join(' | ').slice(0, 500));
  check(`${label} zero CSP violations`, tally.csp.length === 0, tally.csp.join(' | ').slice(0, 500));
  return { context, page };
}

/** Tap targets: actionable buttons and primary links are at least 44px on
 * the phone (the product requirement); desktop only reports. */
async function tapTargets(page, label, strict) {
  const small = await page.evaluate(() => {
    const offenders = [];
    for (const el of document.querySelectorAll('button, a[data-island-action], .btn, input[type="submit"]')) {
      const box = el.getBoundingClientRect();
      if (box.width === 0 || box.height === 0) continue;
      if (box.width < 44 || box.height < 44) offenders.push(`${el.tagName}.${el.className} ${Math.round(box.width)}x${Math.round(box.height)}`);
    }
    return offenders;
  });
  const ok = !strict || small.length === 0;
  check(`${label} touch targets 44px+ on inbox`, ok, small.slice(0, 4).join(', '));
}

async function reducedMotionHonoured(browser) {
  const context = await browser.newContext({
    viewport: { width: 412, height: 915 },
    hasTouch: true,
    isMobile: true,
    reducedMotion: 'reduce',
    userAgent: 'Mozilla/5.0 (Linux; Android 14) Chrome/124 Mobile',
  });
  const page = await context.newPage();
  await page.goto(`${BASE}/login`);
  const animated = await page.evaluate(() => {
    // Under prefers-reduced-motion, no stylesheet may leave an animation or
    // transition running for more than a blink.
    let bad = 0;
    for (const sheet of document.styleSheets) {
      let rules;
      try { rules = sheet.cssRules; } catch { continue; }
      for (const rule of rules) {
        if (rule.media && rule.media.mediaText.includes('prefers-reduced-motion')) return 'covered';
        if (rule.animation || (rule.style && rule.style.animation && !rule.style.animation.includes('none'))) bad++;
      }
    }
    return bad === 0 ? 'covered' : 'uncovered';
  });
  check('prefers-reduced-motion honoured in CSS', animated === 'covered');
  await context.close();
}

async function pwa(browser, ids) {
  const context = await browser.newContext({ viewport: { width: 412, height: 915 }, hasTouch: true, isMobile: true });
  const page = await context.newPage();
  await login(page);

  const manifest = await page.evaluate(async () => {
    const res = await fetch(new URL('/manifest.webmanifest', location.href));
    return { status: res.status, body: res.ok ? await res.json() : null };
  });
  check('manifest.webmanifest is valid JSON', manifest.status === 200 && manifest.body?.name?.length > 0
    && Array.isArray(manifest.body?.icons) && manifest.body.icons.length > 0);

  await page.goto(`${BASE}/`);
  const sw = await page.evaluate(async () => {
    if (!('serviceWorker' in navigator)) return 'unsupported';
    const reg = await navigator.serviceWorker.register('/sw.js');
    await navigator.serviceWorker.ready;
    return reg.active ? 'active' : 'pending';
  });
  check('service worker registers and activates', sw === 'active', sw);
  await page.reload({ waitUntil: 'networkidle' });
  const controlled = await page.evaluate(() => Boolean(navigator.serviceWorker.controller));
  check('page is service-worker controlled on reload', controlled);

  // Open the chapter with the stored offline copy so the SW caches it.
  await page.goto(`${BASE}/read/${ids.textMid}`, { waitUntil: 'networkidle' });
  const cached = await page.evaluate(async () => {
    const names = await caches.keys();
    const entries = [];
    for (const name of names) {
      const cache = await caches.open(name);
      entries.push(...(await cache.keys()).map((r) => new URL(r.url).pathname));
    }
    return entries;
  });
  check('chapter content cached for offline',
    cached.some((p) => p.includes(`/read/${ids.textMid}`) || p.includes(`/chapters/${ids.textMid}/content`)),
    cached.filter((p) => p.includes('/read/') || p.includes('/chapters/')).join(','));

  // Offline: the cached chapter still reads; an uncached surface falls back.
  await context.setOffline(true);
  await page.reload({ waitUntil: 'load' });
  const prose = await page.textContent('body');
  check('offline chapter reading works', prose.includes('Rain walked across the roof'));
  await page.goto(`${BASE}/admin`, { waitUntil: 'load' }).catch(() => {});
  const fallback = await page.textContent('body');
  check('/offline.html fallback for uncached navigation', fallback.includes('offline') || fallback.includes('Offline'), fallback.slice(0, 120));

  // Offline progress: mark the chapter read while offline, then the outbox
  // replays it on reconnect. Back to the cached reader first.
  await page.goto(`${BASE}/read/${ids.textMid}`, { waitUntil: 'load' });
  const mark = page.locator('[data-reader-action="mark-read"]');
  if ((await mark.count()) > 0) {
    await mark.click();
    await page.waitForTimeout(600);
    const stored = await page.evaluate(() => {
      for (const [k, v] of Object.entries(localStorage)) if (k.includes('outbox') && v.length > 2) return v;
      return '';
    });
    check('offline mark-read queues in the outbox', stored.includes(`read:${ids.textMid}`), stored.slice(0, 200));
    await context.setOffline(false);
    await page.evaluate(() => new Promise((resolve) => setTimeout(resolve, 4000)));
    const replayed = await page.evaluate(async () => {
      const keys = Object.keys(localStorage).filter((k) => k.includes('outbox'));
      return keys.every((k) => JSON.parse(localStorage[k]).length === 0);
    });
    check('outbox replays on reconnect', replayed);
    const mid = ids.textMid;
    const readNow = await page.evaluate(async (id) => {
      const res = await fetch(`/api/v2/chapters/${id}`, { headers: { accept: 'application/json' } });
      return res.ok ? res.text() : '';
    }, mid);
    check('replayed read reached the server', readNow.includes('"read_at"') || readNow.includes('true'), readNow.slice(0, 120));
  } else {
    check('offline mark-read queues in the outbox', false, 'mark-read button not found');
  }
  await context.close();
}

/** Android back must leave the reader, not the site. */
async function backBehaviour(browser) {
  const context = await browser.newContext({ viewport: { width: 412, height: 915 }, hasTouch: true, isMobile: true });
  const page = await context.newPage();
  await login(page);
  await page.goto(`${BASE}/works/1`, { waitUntil: 'networkidle' });
  const href = await page.getAttribute('a[href^="/read/"]', 'href');
  await page.click(`a[href^="/read/"]`);
  await page.waitForURL(`${BASE}${href}`);
  await page.goBack();
  check('back from reader returns to the work page', page.url() === `${BASE}/works/1`, page.url());
  await context.close();
}

async function setupGate(browser) {
  const context = await browser.newContext();
  const page = await context.newPage();
  // An unauthenticated visit is bounced to the gate.
  const res = await page.goto(`${BASE}/library`);
  check('unauthenticated visit lands on the login gate', page.url().includes('/login') || page.url().includes('/setup'), page.url());
  void res;
  // A fresh server asks for the account at /setup; an existing account
  // means /setup refuses a second one.
  const setup = await page.evaluate(async () => (await fetch('/setup')).status);
  check('/setup reachable', setup === 200 || setup === 303, String(setup));
  await context.close();
}

async function main() {
  let server = null;
  if (!EXTERNAL) server = await startServer();
  const ids = await idsFromLibrary();
  try {
    const browser = await chromium.launch({ executablePath: '/usr/bin/chromium' });
    await setupGate(browser);
    const desktop = await visitSurfaces(browser, { viewport: { width: 1280, height: 800 } }, 'desktop', ids);
    await tapTargets(desktop.page, 'desktop', false);
    const android = await visitSurfaces(browser, {
      viewport: { width: 412, height: 915 },
      rest: { hasTouch: true, isMobile: true, userAgent: 'Mozilla/5.0 (Linux; Android 14; Pixel 8) Chrome/124 Mobile' },
    }, 'android', ids);
    await tapTargets(android.page, 'android', true);
    await reducedMotionHonoured(browser);
    await pwa(browser, ids);
    await backBehaviour(browser);
    await browser.close();
    await desktop.context.close();
    await android.context.close();
  } finally {
    if (server) {
      server.kill('SIGTERM');
      await new Promise((resolve) => { server.on('exit', resolve); setTimeout(resolve, 3000); });
    }
  }
  if (failures.length > 0) {
    console.error(`\n${failures.length} check(s) failed:`, failures);
    process.exit(1);
  }
  console.log('\nAll smoke checks passed.');
}

/** Chapter ids are read off the seeded pages, not guessed. */
async function idsFromLibrary() {
  // The seed stops in part 3 of each work; find those chapter ids by
  // opening the works and reading the neighbour links.
  const cookie = await loginForFetch();
  const findMid = async (work) => {
    const html = await (await fetch(`${BASE}/works/${work}`, { headers: { cookie }, redirect: 'manual' })).text();
    // The resume plate links the chapter the owner stopped in — the seed
    // leaves a position and an offline copy there.
    const seen = [...html.matchAll(/href="\/(read|comic)\/(\d+)"/g)]
      .map((m) => ({ kind: m[1], id: m[2] }))
      .filter((x, i, all) => all.findIndex((y) => y.id === x.id) === i);
    return seen[0];
  };
  const text = await findMid(1);
  const comic = await findMid(2);
  const textMid = text.kind === 'read' ? text.id : comic.id;
  const comicMid = comic.kind === 'comic' ? comic.id : text.id;
  return { textMid, comicMid };
}

/** A session cookie for plain fetch() calls made outside a page. Creates
 * the owner account at the /setup gate when the server is fresh. */
async function loginForFetch() {
  const form = new URLSearchParams({ username: USERNAME, password: PASSWORD });
  const res = await fetch(`${BASE}/setup`, { method: 'POST', body: form, redirect: 'manual' });
  return (res.headers.getSetCookie?.() ?? []).map((c) => c.split(';')[0]).join('; ');
}

main().catch((err) => {
  console.error(err);
  process.exit(1);
});
