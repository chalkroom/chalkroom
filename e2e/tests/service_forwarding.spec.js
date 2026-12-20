import { test, expect } from '@playwright/test';
import { createRoom, expectDirectMesh, expectNoStorage, inviteFrom, joinRoom, memberRow, newMember } from './helpers.js';

test.describe.configure({ timeout: 120000 });

// Two chalkroom-host apps run for the suite (playwright.config.js), started with no options.
// The sharer adds "Dev site" (the dev server itself) in the panel; the viewer adds nothing.
const SHARER_APP = 7499;
const VIEWER_APP = 7498;
const CODE = 'TEST-0000';
const SITE = 'http://127.0.0.1:3333';

const resetApps = () => Promise.all([SHARER_APP, VIEWER_APP].map((port) => fetch(`http://127.0.0.1:${port}/__test/reset`, { method: 'POST' })));
test.beforeEach(resetApps);
test.afterEach(resetApps);

async function room(browser, names) {
  const members = [];
  for (const name of names) members.push(await newMember(browser, name));
  const adminUrl = await createRoom(members[0].page, { name: names[0] });
  const invite = inviteFrom(adminUrl);
  for (let i = 1; i < names.length; i++) await joinRoom(members[i].page, invite, names[i]);
  for (let i = 0; i < names.length; i++) await expectDirectMesh(members[i].page, names, names[i]);
  return { members, invite };
}

const openServices = async (page) => {
  if (!(await page.locator('#services-modal').isVisible())) await page.locator('#services-btn').click();
  await expect(page.locator('#services-modal')).toBeVisible();
};

/** Pair the page with the app on `port`, from the services panel (no voice seat needed). */
async function pairApp(page, port) {
  await openServices(page);
  await page.locator('#services-modal .service-get-app-btn').first().click();
  await page.locator('#agent-port-input').fill(String(port));
  await page.locator('#agent-code-input').fill(CODE);
  await page.locator('#agent-connect-btn').click();
  await expect(page.locator('#agent-status')).toHaveAttribute('data-status', 'paired');
  await page.locator('#control-host-modal .modal-title-row button').click();
  await openServices(page);
}

const myService = (page) => page.locator('#my-services .my-service');

/** Add a service to the page's own list (not shared yet), as its person would type it. */
async function addService(page, address, label = '') {
  await page.locator('#service-add-address').fill(address);
  await page.locator('#service-add-label').fill(label);
  await page.locator('#service-add-btn').click();
}
const offer = (page) => page.locator('#service-offers .service-offer');

/** The local address the viewer's app listens on, as the panel shows it. */
async function localUrl(page) {
  const link = offer(page).locator('.service-link');
  await expect(link).toBeVisible();
  const url = await link.getAttribute('href');
  expect(url).toMatch(/^http:\/\/127\.0\.0\.1:\d+$/);
  expect(await link.getAttribute('rel')).toBe('noopener noreferrer');
  return url;
}

const bytesOf = async (url) => Buffer.from(await (await fetch(url)).arrayBuffer());
const unreachable = async (url) => fetch(`${url}/health`, { signal: AbortSignal.timeout(3000) }).then(() => false, () => true);

/** Ana shares the service (ask first); Bo has his app paired and the panel open. */
async function sharing(browser, names = ['Ana', 'Bo']) {
  const { members, invite } = await room(browser, names);
  const [ana, bo] = members;
  await pairApp(ana.page, SHARER_APP);
  // Pasted as a web address: only host:port is kept.
  await addService(ana.page, `${SITE}/index.html`, 'Dev site');
  await expect(myService(ana.page)).toContainText('Dev site');
  await myService(ana.page).locator('.service-share-btn').click();
  await expect(myService(ana.page)).toHaveAttribute('data-shared', 'true');
  await pairApp(bo.page, VIEWER_APP);
  await expect(offer(bo.page)).toContainText('Dev site');
  return { members, invite };
}

test('ask first: a member requests, the sharer allows, and the service answers on a local port', async ({ browser }) => {
  const { members: [ana, bo, cy] } = await sharing(browser, ['Ana', 'Bo', 'Cy']);

  // The sharer sees the address; the room is told the label only.
  await expect(myService(ana.page).locator('.service-target')).toHaveText('127.0.0.1:3333');
  await expect(offer(bo.page).locator('.service-mode')).toHaveAttribute('data-open', 'false');
  expect(await bo.page.locator('#services-modal').innerText()).not.toContain('3333');

  // A member without the app sees the offer and what is missing.
  await openServices(cy.page);
  await expect(offer(cy.page)).toContainText('Dev site');
  await expect(offer(cy.page).locator('.service-get-app-btn')).toBeVisible();
  await expect(offer(cy.page).locator('.service-request-btn')).toHaveCount(0);

  // Nothing is granted without the sharer's click.
  await offer(bo.page).locator('.service-request-btn').click();
  await expect(offer(bo.page).locator('.service-waiting')).toBeVisible();
  const prompt = ana.page.locator('.service-prompt');
  await expect(prompt).toContainText('Bo');
  await expect(prompt).toContainText('Dev site');
  await expect(offer(bo.page).locator('.service-link')).toHaveCount(0);
  await prompt.locator('.service-allow-btn').click();
  await expect(prompt).toHaveCount(0);

  const url = await localUrl(bo.page);
  expect(await (await fetch(`${url}/health`)).text()).toBe(await (await fetch(`${SITE}/health`)).text());
  // A page and its largest asset (the wasm, several megabytes), byte-exact through the tunnel.
  const html = await bytesOf(`${SITE}/`);
  expect((await bytesOf(`${url}/`)).equals(html)).toBe(true);
  const wasm = html.toString().match(/[\w./-]+_bg\.wasm/)[0].replace(/^\.?\//, '');
  const direct = await bytesOf(`${SITE}/${wasm}`);
  expect(direct.length).toBeGreaterThan(1_000_000);
  expect((await bytesOf(`${url}/${wasm}`)).equals(direct)).toBe(true);
  // Several connections at once.
  const many = await Promise.all(Array.from({ length: 12 }, () => bytesOf(`${url}/`)));
  for (const body of many) expect(body.equals(html)).toBe(true);

  // Everyone sees that one member is connected; the sharer sees who.
  await expect(myService(ana.page).locator('.service-user')).toContainText('Bo');
  await expect(offer(cy.page).locator('.service-count')).toContainText('1');

  // Removed by the sharer: the local port closes and Bo has to ask again.
  await myService(ana.page).locator('.service-revoke-btn').click();
  await expect(offer(bo.page).locator('.service-request-btn')).toBeVisible();
  await expect(myService(ana.page).locator('.service-user')).toHaveCount(0);
  await expect.poll(() => unreachable(url)).toBe(true);

  // Denied: nothing opens.
  await offer(bo.page).locator('.service-request-btn').click();
  await ana.page.locator('.service-prompt .service-deny-btn').click();
  await expect(offer(bo.page).locator('.service-request-btn')).toBeVisible();
  await expect(offer(bo.page).locator('.service-link')).toHaveCount(0);

  for (const member of [ana, bo, cy]) await expectNoStorage(member.page);
});

test('open to the room: members connect without asking, later joiners too; back to ask-first keeps who is in', async ({ browser }) => {
  const { members: [ana, bo], invite } = await sharing(browser);

  // Opening needs a second look; declining it changes nothing.
  ana.page.once('dialog', (dialog) => dialog.dismiss());
  await myService(ana.page).locator('.service-open-toggle').click();
  await expect(myService(ana.page).locator('.service-open-toggle')).not.toBeChecked();
  await expect(offer(bo.page).locator('.service-mode')).toHaveAttribute('data-open', 'false');
  let warning = '';
  ana.page.once('dialog', (dialog) => {
    warning = dialog.message();
    dialog.accept();
  });
  await myService(ana.page).locator('.service-open-toggle').click();
  await expect(offer(bo.page).locator('.service-mode')).toHaveAttribute('data-open', 'true');
  expect(warning).toContain('Dev site');
  expect(warning).toContain('room link');

  await offer(bo.page).locator('.service-request-btn').click();
  const url = await localUrl(bo.page);
  await expect(ana.page.locator('.service-prompt')).toHaveCount(0);
  expect((await fetch(`${url}/health`)).ok).toBe(true);

  // Someone who joins later hears about the service.
  const cy = await newMember(browser, 'Cy');
  await joinRoom(cy.page, invite, 'Cy');
  await expectDirectMesh(cy.page, ['Ana', 'Bo', 'Cy'], 'Cy');
  await openServices(cy.page);
  await expect(offer(cy.page)).toContainText('Dev site');
  await expect(offer(cy.page).locator('.service-mode')).toHaveAttribute('data-open', 'true');

  // Back to ask-first: Bo stays connected.
  await myService(ana.page).locator('.service-open-toggle').click();
  await expect(offer(bo.page).locator('.service-mode')).toHaveAttribute('data-open', 'false');
  await expect(offer(bo.page).locator('.service-link')).toBeVisible();
  expect((await fetch(`${url}/health`)).ok).toBe(true);

  // Blocked: disconnected at once, and asking again gets nowhere.
  await myService(ana.page).locator('.service-block-btn').click();
  await expect(offer(bo.page).locator('.service-request-btn')).toBeVisible();
  await expect.poll(() => unreachable(url)).toBe(true);
  await expect(ana.page.locator('#service-blocked .service-user')).toContainText('Bo');
  await offer(bo.page).locator('.service-request-btn').click();
  await expect(offer(bo.page).locator('.service-request-btn')).toBeVisible();
  await expect(ana.page.locator('.service-prompt')).toHaveCount(0);

  // Unblocked: Bo may ask again (and now has to, the service being ask-first).
  await ana.page.locator('#service-blocked .service-unblock-btn').click();
  await offer(bo.page).locator('.service-request-btn').click();
  await ana.page.locator('.service-prompt .service-allow-btn').click();
  expect((await fetch(`${await localUrl(bo.page)}/health`)).ok).toBe(true);
});

test('access ends when the sharer stops sharing, when the app is stopped, and when the member leaves', async ({ browser }) => {
  const { members: [ana, bo] } = await sharing(browser);
  const connect = async () => {
    await offer(bo.page).locator('.service-request-btn').click();
    await ana.page.locator('.service-prompt .service-allow-btn').click();
    return localUrl(bo.page);
  };

  // Stop sharing: the offer is gone for everyone.
  let url = await connect();
  await myService(ana.page).locator('.service-stop-btn').click();
  await expect(offer(bo.page)).toHaveCount(0);
  await expect.poll(() => unreachable(url)).toBe(true);

  // Shared again, then the sharer's app is stopped on its computer.
  await myService(ana.page).locator('.service-share-btn').click();
  url = await connect();
  await fetch(`http://127.0.0.1:${SHARER_APP}/__test/reset`, { method: 'POST' });
  await expect(offer(bo.page)).toHaveCount(0);
  await expect(myService(ana.page)).toHaveCount(0);
  await expect.poll(() => unreachable(url)).toBe(true);

  // Paired and shared again; this time the member disconnects, then leaves.
  await ana.page.locator('#services-modal .modal-title-row button').click();
  await pairApp(ana.page, SHARER_APP);
  await myService(ana.page).locator('.service-share-btn').click();
  url = await connect();
  await offer(bo.page).locator('.service-release-btn').click();
  await expect(myService(ana.page).locator('.service-user')).toHaveCount(0);
  await expect.poll(() => unreachable(url)).toBe(true);
  url = await connect();
  await expect(myService(ana.page).locator('.service-user')).toHaveCount(1);
  await bo.page.evaluate(() => window.__chalkroom.awayGraceMs(1500));
  await ana.page.evaluate(() => window.__chalkroom.awayGraceMs(1500));
  await bo.context.close();
  await expect(myService(ana.page).locator('.service-user')).toHaveCount(0, { timeout: 30000 });
});

test('a rotated link keeps the service shared; members connect again', async ({ browser }) => {
  const { members: [ana, bo] } = await sharing(browser);
  await offer(bo.page).locator('.service-request-btn').click();
  await ana.page.locator('.service-prompt .service-allow-btn').click();
  const before = await localUrl(bo.page);

  await ana.page.locator('#services-modal .modal-title-row button').click();
  ana.page.once('dialog', (dialog) => dialog.accept());
  await ana.page.locator('#rotate-link-btn').click();
  await expect(memberRow(bo.page, 'Ana')).toBeVisible({ timeout: 30000 });
  await expectDirectMesh(bo.page, ['Ana', 'Bo'], 'Bo');

  // Still shared in the new room, but nobody is connected until they ask again.
  await openServices(ana.page);
  await expect(myService(ana.page)).toHaveAttribute('data-shared', 'true');
  await expect(myService(ana.page).locator('.service-user')).toHaveCount(0);
  await openServices(bo.page);
  await expect(offer(bo.page).locator('.service-request-btn')).toBeVisible({ timeout: 20000 });
  await expect.poll(() => unreachable(before)).toBe(true);
  await offer(bo.page).locator('.service-request-btn').click();
  await ana.page.locator('.service-prompt .service-allow-btn').click();
  expect((await fetch(`${await localUrl(bo.page)}/health`)).ok).toBe(true);
});

test('the list of services is kept in the tab: added, refused, removed, at most four, never shared unasked', async ({ browser }) => {
  const { members: [ana, bo] } = await room(browser, ['Ana', 'Bo']);
  // Without the app there is nothing to add to.
  await openServices(ana.page);
  await expect(ana.page.locator('#service-add-form')).toHaveCount(0);
  await ana.page.locator('#services-modal .modal-title-row button').click();
  await pairApp(ana.page, SHARER_APP);
  await pairApp(bo.page, VIEWER_APP);
  await expect(myService(ana.page)).toHaveCount(0);

  // Not an address: said so, nothing added.
  for (const bad of ['', 'localhost', 'ftp://127.0.0.1:21', '127.0.0.1:99999', 'a b:80']) {
    await addService(ana.page, bad, 'Nope');
    await expect(ana.page.locator('.service-add-error')).toBeVisible();
    await expect(myService(ana.page)).toHaveCount(0);
  }
  await addService(ana.page, '127.0.0.1:3333');
  await expect(ana.page.locator('.service-add-error')).toHaveCount(0);
  await expect(myService(ana.page)).toHaveCount(1);
  await expect(myService(ana.page).locator('.service-label')).toHaveText('Service 1');
  await expect(myService(ana.page).locator('.service-target')).toHaveText('127.0.0.1:3333');
  await expect(ana.page.locator('#service-add-address')).toHaveValue('');
  // Listed is not shared: the room hears nothing until Share is pressed.
  await expect(myService(ana.page)).toHaveAttribute('data-shared', 'false');
  await ana.page.waitForTimeout(1500);
  await expect(offer(bo.page)).toHaveCount(0);

  // Removed, and the id is free again; the form goes away at four.
  await myService(ana.page).locator('.service-remove-btn').click();
  await expect(myService(ana.page)).toHaveCount(0);
  for (const [i, name] of ['One', 'Two', 'Three', 'Four'].entries()) {
    await addService(ana.page, `127.0.0.1:${3333 + i}`, name);
    await expect(myService(ana.page)).toHaveCount(i + 1);
  }
  await expect(ana.page.locator('#service-add-form')).toHaveCount(0);
  await myService(ana.page).nth(1).locator('.service-remove-btn').click();
  await expect(ana.page.locator('#service-add-form')).toBeVisible();
  await expect(myService(ana.page).locator('.service-label')).toHaveText(['One', 'Three', 'Four']);

  // The first works end to end; one that points at a closed port just fails to connect.
  await myService(ana.page).first().locator('.service-share-btn').click();
  await expect(myService(ana.page).first().locator('.service-remove-btn')).toHaveCount(0);
  await expect(offer(bo.page)).toHaveCount(1);
  await expect(offer(bo.page)).toContainText('One');
  await expect(offer(bo.page)).not.toContainText('127.0.0.1:3333');
  await offer(bo.page).locator('.service-request-btn').click();
  await ana.page.locator('.service-prompt .service-allow-btn').click();
  expect((await fetch(`${await localUrl(bo.page)}/health`)).ok).toBe(true);

  // The list is the tab's: it survives the app being paired again, and a reload forgets it.
  await fetch(`http://127.0.0.1:${SHARER_APP}/__test/reset`, { method: 'POST' });
  await expect(myService(ana.page)).toHaveCount(0);
  await ana.page.locator('#services-modal .modal-title-row button').click();
  await pairApp(ana.page, SHARER_APP);
  await expect(myService(ana.page).locator('.service-label')).toHaveText(['One', 'Three', 'Four']);
  await expect(myService(ana.page).first()).toHaveAttribute('data-shared', 'false');
  expect(await ana.page.evaluate(() => localStorage.length + sessionStorage.length)).toBe(0);
});
