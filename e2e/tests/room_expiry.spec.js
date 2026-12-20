// Room expiry: a room created with an end date is over for every tab at that moment.
import { test, expect } from '@playwright/test';
import { createRoom, expectDirectMesh, expectNoStorage, inviteFrom, joinRoom, newMember, sendMessage } from './helpers.js';

test.describe.configure({ timeout: 120000 });

const withExp = (url, secs) => url.replace(/&exp=\d+/, '') + `&exp=${secs}`;
const nowSecs = () => Math.floor(Date.now() / 1000);

test('the end chosen at creation is in the link and counted down for every member', async ({ browser }) => {
  const ana = await newMember(browser, 'Ana');
  const bo = await newMember(browser, 'Bo');
  await ana.page.goto('/');
  // Off by default: no exp in the link, no badge.
  await expect(ana.page.locator('#exp-select')).toHaveValue('0');
  const before = nowSecs();
  const url = await createRoom(ana.page, { name: 'Ana', exp: 3600 });
  const exp = Number(new URL(url).hash.match(/exp=(\d+)/)[1]);
  expect(exp).toBeGreaterThanOrEqual(before + 3600);
  expect(exp).toBeLessThanOrEqual(nowSecs() + 3600);
  await expect(ana.page.locator('.exp-badge')).toHaveText('⌛ 59 min');
  // The invite carries the same end.
  const invite = inviteFrom(url);
  expect(invite).toContain(`exp=${exp}`);
  await joinRoom(bo.page, invite, 'Bo');
  await expect(bo.page.locator('.exp-badge')).toHaveText('⌛ 59 min');
  await expect(bo.page.locator('.exp-badge')).toHaveAttribute('data-ends', String(exp * 1000));
  for (const m of [ana, bo]) await m.context.close();

  const plain = await newMember(browser, 'Cy');
  expect(await createRoom(plain.page, { name: 'Cy' })).not.toContain('exp=');
  await expect(plain.page.locator('.exp-badge')).toHaveCount(0);
  await plain.context.close();
});

test('when the time is up every tab erases the room and leaves, and the link opens nothing', async ({ browser }) => {
  const ana = await newMember(browser, 'Ana');
  const bo = await newMember(browser, 'Bo');
  const cy = await newMember(browser, 'Cy');
  // The form offers an hour at least; the link takes any moment, which a test can wait for.
  const admin = withExp(await createRoom(ana.page, { name: 'Ana' }), nowSecs() + 25);
  const invite = inviteFrom(admin);
  await ana.page.goto('about:blank');
  await joinRoom(ana.page, admin, 'Ana');
  await joinRoom(bo.page, invite, 'Bo');
  await expectDirectMesh(ana.page, ['Ana', 'Bo'], 'Ana');
  await sendMessage(ana.page, 'gone with the room');
  await expect(bo.page.locator('.message-bubble', { hasText: 'gone with the room' })).toBeVisible();
  await expect(bo.page.locator('.exp-badge')).toHaveText(/⌛ \d+ s/);
  // Cy has the link open on the join screen, without entering.
  await cy.page.goto(invite);
  await expect(cy.page.locator('#enter-room-btn')).toBeVisible();

  for (const m of [ana, bo, cy]) {
    await expect(m.page.locator('.room-expired')).toBeVisible({ timeout: 40000 });
    await expect(m.page.locator('.message-bubble')).toHaveCount(0);
    await expect(m.page.locator('footer.input-bar')).toHaveCount(0);
    await expectNoStorage(m.page);
  }
  await expect(ana.page.locator('.room-expired h2')).toHaveText('This room has ended');

  // Opening the link again, or reloading, shows the same screen: nobody is in the room.
  await bo.page.reload();
  await expect(bo.page.locator('.room-expired')).toBeVisible();
  await expect(bo.page.locator('#enter-room-btn')).toHaveCount(0);
  const dee = await newMember(browser, 'Dee');
  await dee.page.goto(invite);
  await expect(dee.page.locator('.room-expired')).toBeVisible();
  await dee.page.locator('#expired-back-btn').click();
  await expect(dee.page.locator('#create-room-btn')).toBeVisible();
  expect(new URL(dee.page.url()).hash).toBe('');
});

test('a rotated link keeps the end, and an end that is not a date is no end', async ({ browser }) => {
  const ana = await newMember(browser, 'Ana');
  const bo = await newMember(browser, 'Bo');
  const exp = nowSecs() + 7200;
  const admin = withExp(await createRoom(ana.page, { name: 'Ana' }), exp);
  await ana.page.goto('about:blank');
  await joinRoom(ana.page, admin, 'Ana');
  await joinRoom(bo.page, inviteFrom(admin), 'Bo');
  await expectDirectMesh(ana.page, ['Ana', 'Bo'], 'Ana');
  const oldRoom = new URL(bo.page.url()).hash.match(/room=([^&]+)/)[1];
  ana.page.once('dialog', (dialog) => dialog.accept());
  await ana.page.locator('#rotate-link-btn').click();
  await expect.poll(() => new URL(bo.page.url()).hash.match(/room=([^&]+)/)[1], { timeout: 20000 }).not.toBe(oldRoom);
  for (const m of [ana, bo]) {
    expect(m.page.url()).toContain(`exp=${exp}`);
    await expect(m.page.locator('.exp-badge')).toHaveText('⌛ 119 min');
  }
  for (const m of [ana, bo]) await m.context.close();

  // 5 is not a moment a room can end at: the link is a room without an end, not an ended one.
  const cy = await newMember(browser, 'Cy');
  const odd = `${await createRoom(cy.page, { name: 'Cy' })}&exp=5`;
  await cy.page.goto('about:blank');
  await joinRoom(cy.page, odd, 'Cy');
  await expect(cy.page.locator('.exp-badge')).toHaveCount(0);
  await cy.page.waitForTimeout(3000);
  await expect(cy.page.locator('footer.input-bar')).toBeVisible();
});
