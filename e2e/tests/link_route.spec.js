import Turn from 'node-turn';
import { test, expect } from '@playwright/test';
import { createRoom, expectDirectMesh, inviteFrom, memberRow, newMember, sendMessage } from './helpers.js';

// A link that runs through a TURN relay server says so ("relayed"), and in a room that
// doesn't hide addresses the side that dialed keeps trying for a direct route.
let turn;
const TURN_PORT = 34786;
const TURN_SERVERS = { iceServers: [{ urls: [`turn:127.0.0.1:${TURN_PORT}?transport=udp`], username: 'chalkroom', credential: 'test-secret' }] };

test.beforeAll(() => {
  turn = new Turn({
    listeningIps: ['127.0.0.1'],
    relayIps: ['127.0.0.1'],
    listeningPort: TURN_PORT,
    authMech: 'long-term',
    credentials: { chalkroom: 'test-secret' },
    debugLevel: 'OFF',
  });
  turn.start();
});
test.afterAll(() => turn.stop());

const selfPubkey = (page) => page.evaluate(() => window.__chalkroom.selfPubkey());
/** What `page` measured for its link to `pubkey`: `{ route, tries }`. */
const routeTo = (page, pubkey) => page.evaluate((pk) => window.__chalkroom.routeState().find((r) => r.pubkey === pk) ?? null, pubkey);

async function joinHidden(page, invite, name) {
  await page.goto(invite);
  await page.locator('#enter-room-btn').waitFor();
  await page.locator('#hide-my-ip-checkbox').check();
  await page.locator('#name-input').fill(name);
  await page.locator('#enter-room-btn').click();
}

test('a link through TURN reads relayed, is retried for a direct route, and moves to one when it works', async ({ browser }) => {
  test.setTimeout(180000);
  const ana = await newMember(browser, 'Ana');
  const cy = await newMember(browser, 'Cy');
  for (const m of [ana, cy]) await m.context.route('**/ice-servers', (route) => route.fulfill({ json: TURN_SERVERS }));
  // Ana must be the side that dials Bo (the lower key) to be the one that retries: she
  // opens rooms until her key is in the lowest quarter, so nearly every Bo lands above it.
  let adminUrl;
  let anaKey;
  for (let attempt = 0; ; attempt += 1) {
    expect(attempt).toBeLessThan(60);
    adminUrl = await createRoom(ana.page, { name: 'Ana' });
    anaKey = await selfPubkey(ana.page);
    if (anaKey < '4') break;
  }
  const invite = inviteFrom(adminUrl);
  // A Bo that is closed to come in again is forgotten at once instead of listed as away.
  await ana.page.evaluate(() => window.__chalkroom.awayGraceMs(1000));

  // Cy doesn't hide anything: a plain direct link, never retried.
  await cy.page.goto(invite);
  await cy.page.locator('#name-input').fill('Cy');
  await cy.page.locator('#enter-room-btn').click();
  await expectDirectMesh(ana.page, ['Ana', 'Cy'], 'Ana');
  const cyKey = await selfPubkey(cy.page);
  await expect.poll(async () => (await routeTo(ana.page, cyKey))?.route, { timeout: 20000 }).toBe('direct');
  await expect(memberRow(ana.page, 'Cy')).toHaveAttribute('data-route', '');
  await expect(memberRow(ana.page, 'Cy').locator('.member-link')).toHaveText('direct');

  // Bo hides its address: TURN only. It comes in again under a new identity in the rare
  // case its key is below Ana's.
  let bo;
  let boKey;
  for (let attempt = 0; ; attempt += 1) {
    expect(attempt).toBeLessThan(10);
    bo = await newMember(browser, 'Bo');
    await bo.context.route('**/ice-servers', (route) => route.fulfill({ json: TURN_SERVERS }));
    await joinHidden(bo.page, invite, 'Bo');
    await bo.page.waitForFunction(() => window.__chalkroom?.selfPubkey?.());
    boKey = await selfPubkey(bo.page);
    if (anaKey < boKey) break;
    await bo.context.close();
    await expect(memberRow(ana.page, 'Bo')).toHaveCount(0, { timeout: 20000 });
  }
  await expectDirectMesh(ana.page, ['Ana', 'Cy', 'Bo'], 'Ana');
  await expectDirectMesh(bo.page, ['Ana', 'Cy', 'Bo'], 'Bo');

  // Both ends of a relayed link say so; the link between Ana and Cy stays "direct".
  await expect(memberRow(ana.page, 'Bo')).toHaveAttribute('data-route', 'relayed', { timeout: 20000 });
  await expect(memberRow(ana.page, 'Bo').locator('.member-link')).toHaveText('relayed');
  await expect(memberRow(ana.page, 'Bo').locator('.member-dot')).toHaveClass(/link-relayed/);
  await expect(memberRow(bo.page, 'Ana')).toHaveAttribute('data-route', 'relayed', { timeout: 20000 });
  await expect(memberRow(bo.page, 'Cy')).toHaveAttribute('data-route', 'relayed', { timeout: 20000 });
  await expect(memberRow(ana.page, 'Cy')).toHaveAttribute('data-route', '');

  // Ana tries for a direct route; Bo still hides, so every try ends relayed again, and
  // the link carries on through them. Bo itself never tries.
  await ana.page.evaluate(() => window.__chalkroom.routeRetryMs(1000));
  await bo.page.evaluate(() => window.__chalkroom.routeRetryMs(1000));
  await expect.poll(async () => (await routeTo(ana.page, boKey))?.tries, { timeout: 60000 }).toBeGreaterThanOrEqual(2);
  expect((await routeTo(ana.page, boKey)).route).toBe('relayed');
  expect((await routeTo(ana.page, cyKey)).tries).toBe(0);
  expect((await routeTo(bo.page, anaKey)).tries).toBe(0);
  await expect(memberRow(ana.page, 'Bo')).toHaveAttribute('data-link', 'direct');
  await sendMessage(ana.page, 'still here after the tries');
  await expect(bo.page.locator('.message-row', { hasText: 'still here after the tries' })).toBeVisible({ timeout: 10000 });
  await sendMessage(bo.page, 'and back');
  await expect(ana.page.locator('.message-row', { hasText: 'and back' })).toBeVisible({ timeout: 10000 });

  // The mesh map draws our relayed link apart from the direct one.
  await ana.page.locator('#mesh-map-btn').click();
  await expect(ana.page.locator('.mesh-edge[data-mine="true"]')).toHaveCount(2);
  await expect(ana.page.locator('.mesh-edge[data-relayed="true"]')).toHaveCount(1);
  await ana.page.locator('#mesh-close-btn').click();

  // Once a direct route works (Bo stops hiding), the next try moves the same link to it.
  await bo.page.evaluate(() => window.__chalkroom.allowDirectRoutes());
  await ana.page.evaluate(() => window.__chalkroom.routeRetryMs(1000));
  await expect.poll(async () => (await routeTo(ana.page, boKey))?.route, { timeout: 60000 }).toBe('direct');
  await expect(memberRow(ana.page, 'Bo')).toHaveAttribute('data-route', '', { timeout: 20000 });
  await expect(memberRow(ana.page, 'Bo').locator('.member-link')).toHaveText('direct');
  // The answering side follows once its browser has moved over too (some 20 s later in Chrome).
  await expect(memberRow(bo.page, 'Ana')).toHaveAttribute('data-route', '', { timeout: 60000 });
  await sendMessage(bo.page, 'straight to you now');
  await expect(ana.page.locator('.message-row', { hasText: 'straight to you now' })).toBeVisible({ timeout: 10000 });
  // Nobody was shown leaving or joining again: it is the same link throughout.
  await expect(ana.page.locator('.system-notice', { hasText: 'Bo left' })).toHaveCount(0);

  for (const m of [ana, bo, cy]) await m.context.close();
});
