// Rekey on leave: in a room created with it, a member's departure moves everyone still
// there to a new key, so the one who left can't read what follows.
import { test, expect } from '@playwright/test';
import { createRoom, expectDirectMesh, expectNoStorage, inviteFrom, joinRoom, newMember, sendMessage } from './helpers.js';

test.describe.configure({ timeout: 180000 });

const roomOf = (page) => new URL(page.url()).hash.match(/room=([^&]+)/)[1];
const leave = (page) => page.locator('#wipe-session-btn').click();
const bubble = (page, text) => page.locator('.message-bubble', { hasText: text });

test('after a member leaves, the others move to a new key and the old link reaches nobody', async ({ browser }) => {
  const ana = await newMember(browser, 'Ana');
  const bo = await newMember(browser, 'Bo');
  const cy = await newMember(browser, 'Cy');
  await ana.page.goto('/');
  await expect(ana.page.locator('#rekey-leave-checkbox')).not.toBeChecked();
  const admin = await createRoom(ana.page, { name: 'Ana', rekeyOnLeave: true });
  expect(admin).toContain('rol=1');
  const invite = inviteFrom(admin);
  expect(invite).toContain('rol=1');
  await joinRoom(bo.page, invite, 'Bo');
  await joinRoom(cy.page, invite, 'Cy');
  for (const [m, name] of [[ana, 'Ana'], [bo, 'Bo'], [cy, 'Cy']]) await expectDirectMesh(m.page, ['Ana', 'Bo', 'Cy'], name);
  await expect(bo.page.locator('.rekey-leave-badge')).toBeVisible();
  await sendMessage(ana.page, 'said while Cy was here');
  await expect(cy.page.locator('.message-bubble', { hasText: 'said while Cy was here' })).toBeVisible();
  const oldRoom = roomOf(ana.page);

  await leave(cy.page);
  await expect(ana.page.locator('.member-row')).toHaveCount(2);
  // Not at once: a member who only reloaded gets the time to be back.
  await ana.page.waitForTimeout(8000);
  expect(roomOf(ana.page)).toBe(oldRoom);
  expect(roomOf(bo.page)).toBe(oldRoom);

  await expect.poll(() => roomOf(ana.page), { timeout: 40000 }).not.toBe(oldRoom);
  await expect.poll(() => roomOf(bo.page), { timeout: 20000 }).toBe(roomOf(ana.page));
  for (const [m, name] of [[ana, 'Ana'], [bo, 'Bo']]) {
    expect(m.page.url()).toContain('rol=1');
    await expectDirectMesh(m.page, ['Ana', 'Bo'], name);
    await expect(bubble(m.page, 'said while Cy was here')).toBeVisible();
    await expect(m.page.locator('.rekey-leave-badge')).toBeVisible();
  }
  await sendMessage(ana.page, 'said after Cy left');
  await expect(bubble(bo.page, 'said after Cy left')).toBeVisible();

  // Cy comes back with the link it had: the room it opens is empty.
  await cy.page.goto('about:blank');
  await joinRoom(cy.page, invite, 'Cy');
  await cy.page.waitForTimeout(8000);
  await expect(cy.page.locator('.member-row')).toHaveCount(1);
  await expect(bubble(cy.page, 'said after Cy left')).toHaveCount(0);
  await expect(ana.page.locator('.member-row')).toHaveCount(2);
  // One departure, one move.
  const moved = roomOf(ana.page);
  await ana.page.waitForTimeout(6000);
  expect(roomOf(ana.page)).toBe(moved);
  await expectNoStorage(ana.page);
});

test('a member who reloads is back in time and moves with the others', async ({ browser }) => {
  const ana = await newMember(browser, 'Ana');
  const bo = await newMember(browser, 'Bo');
  const invite = inviteFrom(await createRoom(ana.page, { name: 'Ana', rekeyOnLeave: true }));
  await joinRoom(bo.page, invite, 'Bo');
  await expectDirectMesh(ana.page, ['Ana', 'Bo'], 'Ana');
  const oldRoom = roomOf(ana.page);
  await sendMessage(ana.page, 'before the reload');

  await bo.page.reload();
  await bo.page.locator('#enter-room-btn').waitFor();
  await bo.page.locator('#name-input').fill('Bo');
  await bo.page.locator('#enter-room-btn').click();
  await expectDirectMesh(ana.page, ['Ana', 'Bo'], 'Ana');

  await expect.poll(() => roomOf(ana.page), { timeout: 40000 }).not.toBe(oldRoom);
  await expect.poll(() => roomOf(bo.page), { timeout: 20000 }).toBe(roomOf(ana.page));
  for (const [m, name] of [[ana, 'Ana'], [bo, 'Bo']]) await expectDirectMesh(m.page, ['Ana', 'Bo'], name);
  await sendMessage(bo.page, 'after the move');
  await expect(bubble(ana.page, 'after the move')).toBeVisible();
  await expect(bubble(bo.page, 'before the reload')).toBeVisible();
});

test('nothing moves without the option, and an admin alone waits for company', async ({ browser }) => {
  // A plain room: a departure changes nothing.
  const ana = await newMember(browser, 'Ana');
  const bo = await newMember(browser, 'Bo');
  const cy = await newMember(browser, 'Cy');
  const plain = await createRoom(ana.page, { name: 'Ana' });
  expect(plain).not.toContain('rol=');
  await expect(ana.page.locator('.rekey-leave-badge')).toHaveCount(0);
  await joinRoom(bo.page, inviteFrom(plain), 'Bo');
  await joinRoom(cy.page, inviteFrom(plain), 'Cy');
  await expectDirectMesh(ana.page, ['Ana', 'Bo', 'Cy'], 'Ana');
  const plainRoom = roomOf(ana.page);

  // A room with the option where the admin stays behind alone.
  const dee = await newMember(browser, 'Dee');
  const eli = await newMember(browser, 'Eli');
  const invite = inviteFrom(await createRoom(dee.page, { name: 'Dee', rekeyOnLeave: true }));
  await joinRoom(eli.page, invite, 'Eli');
  await expectDirectMesh(dee.page, ['Dee', 'Eli'], 'Dee');
  const firstRoom = roomOf(dee.page);

  await leave(cy.page);
  await leave(eli.page);
  await expect(ana.page.locator('.member-row')).toHaveCount(2);
  await expect(dee.page.locator('.member-row')).toHaveCount(1);
  await ana.page.waitForTimeout(27000);
  expect(roomOf(ana.page)).toBe(plainRoom);
  expect(roomOf(bo.page)).toBe(plainRoom);
  // Alone, Dee kept the link: whoever holds the invite still finds the room...
  expect(roomOf(dee.page)).toBe(firstRoom);
  const fay = await newMember(browser, 'Fay');
  await joinRoom(fay.page, invite, 'Fay');
  await expectDirectMesh(dee.page, ['Dee', 'Fay'], 'Dee');
  // ...and with company the move that was due happens.
  await expect.poll(() => roomOf(dee.page), { timeout: 20000 }).not.toBe(firstRoom);
  await expect.poll(() => roomOf(fay.page), { timeout: 20000 }).toBe(roomOf(dee.page));
  for (const [m, name] of [[dee, 'Dee'], [fay, 'Fay']]) await expectDirectMesh(m.page, ['Dee', 'Fay'], name);
});
