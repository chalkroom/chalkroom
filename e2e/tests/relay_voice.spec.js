import { test, expect } from '@playwright/test';
import { createRoom, expectDirectMesh, expectNoStorage, inviteFrom, joinRoom, joinVoice, memberRow, newMember, voiceChip } from './helpers.js';

test.describe.configure({ timeout: 120000 });

const stats = (page) => page.evaluate(() => window.__chalkroom.relayVoiceStats());
const key = (page) => page.evaluate(() => window.__chalkroom.selfPubkey());

/** Ana, Bo and Cy in a room where Ana and Cy can't link directly (a NAT pair): Bo is between them. */
async function splitRoom(browser) {
  const [ana, bo, cy] = await Promise.all(['Ana', 'Bo', 'Cy'].map((name) => newMember(browser, name)));
  const invite = inviteFrom(await createRoom(ana.page, { name: 'Ana' }));
  await joinRoom(bo.page, invite, 'Bo');
  await joinRoom(cy.page, invite, 'Cy');
  for (const [m, name] of [[ana, 'Ana'], [bo, 'Bo'], [cy, 'Cy']]) await expectDirectMesh(m.page, ['Ana', 'Bo', 'Cy'], name);
  const [anaKey, cyKey] = [await key(ana.page), await key(cy.page)];
  await ana.page.evaluate((pk) => window.__chalkroom.blockPeer(pk), cyKey);
  await cy.page.evaluate((pk) => window.__chalkroom.blockPeer(pk), anaKey);
  await expect(memberRow(ana.page, 'Cy')).toHaveAttribute('data-link', 'via', { timeout: 15000 });
  await expect(memberRow(cy.page, 'Ana')).toHaveAttribute('data-link', 'via', { timeout: 15000 });
  return { ana, bo, cy, anaKey, cyKey };
}

/** Whether `page` is playing a live stream as the member `pubkey`'s voice. */
const playing = (page, pubkey) => page.evaluate((pk) => {
  const el = [...document.querySelectorAll('audio.remote-audio')].find((a) => a.id.includes(pk));
  return !!el && !!el.srcObject && el.srcObject.active && !el.paused;
}, pubkey);

test('two members without a direct link hear each other through a third, who is not in voice', async ({ browser }) => {
  const { ana, bo, cy, anaKey, cyKey } = await splitRoom(browser);
  await joinVoice(ana.page);
  await joinVoice(cy.page);

  // Each shows the other as reached through someone, not as silent.
  await expect(voiceChip(cy.page, 'Ana').locator('.voice-chip-relayed')).toBeVisible({ timeout: 15000 });
  await expect(voiceChip(ana.page, 'Cy').locator('.voice-chip-relayed')).toBeVisible({ timeout: 15000 });
  await expect(voiceChip(cy.page, 'Ana').locator('.voice-chip-warn')).toHaveCount(0);

  // Frames leave Ana, pass through Bo, and are decoded and played at Cy (and back).
  await expect.poll(async () => (await stats(ana.page)).sent, { timeout: 20000 }).toBeGreaterThan(50);
  await expect.poll(async () => (await stats(bo.page)).forwarded, { timeout: 20000 }).toBeGreaterThan(100);
  await expect.poll(async () => (await stats(cy.page)).played, { timeout: 20000 }).toBeGreaterThan(50);
  await expect.poll(async () => (await stats(ana.page)).played, { timeout: 20000 }).toBeGreaterThan(50);
  expect(await playing(cy.page, anaKey)).toBe(true);
  expect(await playing(ana.page, cyKey)).toBe(true);
  // What is played is the fake microphone's sound, not silence: the speaking ring follows it.
  await expect(voiceChip(cy.page, 'Ana')).toHaveAttribute('data-speaking', 'true', { timeout: 15000 });

  // Bo only passes packets on: it plays nothing and sends no voice of its own.
  const middle = await stats(bo.page);
  expect(middle.played).toBe(0);
  expect(middle.sent).toBe(0);
  expect(middle.targets).toHaveLength(0);
  expect(await bo.page.locator('audio.remote-audio').count()).toBe(0);

  // Muted: nothing is encoded or sent any more.
  await ana.page.locator('#mic-btn').click();
  await expect(voiceChip(cy.page, 'Ana')).toHaveAttribute('data-mic', 'off', { timeout: 10000 });
  await ana.page.waitForTimeout(500);
  const quiet = (await stats(ana.page)).sent;
  await ana.page.waitForTimeout(1500);
  expect((await stats(ana.page)).sent).toBe(quiet);
  await ana.page.locator('#mic-btn').click();
  await expect.poll(async () => (await stats(ana.page)).sent, { timeout: 10000 }).toBeGreaterThan(quiet + 20);

  // Leaving voice ends it on both sides.
  await cy.page.locator('#leave-voice-btn').click();
  await expect(ana.page.locator('.voice-chip')).toHaveCount(1, { timeout: 10000 });
  await expect.poll(async () => (await stats(ana.page)).targets.length).toBe(0);
  await expect.poll(() => playing(ana.page, cyKey)).toBe(false);
  const after = (await stats(ana.page)).sent;
  await ana.page.waitForTimeout(1500);
  expect((await stats(ana.page)).sent).toBe(after);

  await expectNoStorage(cy.page);
  for (const m of [ana, bo, cy]) await m.context.close();
});

test('the member in between passes on only sealed packets, and only between members in voice', async ({ browser }) => {
  const { ana, bo, cy, anaKey, cyKey } = await splitRoom(browser);
  await joinVoice(ana.page);
  await joinVoice(bo.page);
  await joinVoice(cy.page);
  await expect(voiceChip(cy.page, 'Ana').locator('.voice-chip-relayed')).toBeVisible({ timeout: 15000 });
  // Bo, in voice too, is heard directly; Ana through Bo.
  await expect(voiceChip(cy.page, 'Bo').locator('.voice-chip-relayed')).toHaveCount(0);
  await expect.poll(async () => (await stats(cy.page)).played, { timeout: 20000 }).toBeGreaterThan(50);
  expect(await playing(cy.page, anaKey)).toBe(true);
  expect((await stats(bo.page)).played).toBe(0);

  // Once Cy leaves voice, Bo stops passing Ana's packets on (Ana stops sending them too).
  await cy.page.locator('#leave-voice-btn').click();
  await expect(bo.page.locator('.voice-chip')).toHaveCount(2, { timeout: 10000 });
  await bo.page.waitForTimeout(1000);
  const passed = (await stats(bo.page)).forwarded;
  await bo.page.waitForTimeout(1500);
  expect((await stats(bo.page)).forwarded).toBe(passed);

  // A direct link takes over when the pair can connect after all.
  await joinVoice(cy.page);
  await expect(voiceChip(cy.page, 'Ana').locator('.voice-chip-relayed')).toBeVisible({ timeout: 15000 });
  await ana.page.evaluate((pk) => window.__chalkroom.unblockPeer(pk), cyKey);
  await cy.page.evaluate((pk) => window.__chalkroom.unblockPeer(pk), anaKey);
  await expect(memberRow(cy.page, 'Ana')).toHaveAttribute('data-link', 'direct', { timeout: 45000 });
  await expect(voiceChip(cy.page, 'Ana').locator('.voice-chip-relayed')).toHaveCount(0, { timeout: 15000 });
  await expect.poll(async () => (await stats(cy.page)).targets.length, { timeout: 10000 }).toBe(0);
  await expect.poll(() => playing(cy.page, anaKey), { timeout: 15000 }).toBe(true);
  const direct = (await stats(ana.page)).sent;
  await ana.page.waitForTimeout(1500);
  expect((await stats(ana.page)).sent).toBe(direct);

  for (const m of [ana, bo, cy]) await m.context.close();
});
