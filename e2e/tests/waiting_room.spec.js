import { test, expect } from '@playwright/test';
import {
  askToJoin, createRoom, expectDirectMesh, expectNoStorage, inviteFrom, joinPrompt, joinRoom, newMember, sendMessage,
} from './helpers.js';

const hashParam = (url, key) => new URLSearchParams(new URL(url).hash.slice(1)).get(key);

test('a waiting room: the invite only lets people ask, an admin lets them in or declines', async ({ browser }) => {
  test.setTimeout(90000);
  const ana = await newMember(browser, 'Ana');
  const bo = await newMember(browser, 'Bo');
  const cy = await newMember(browser, 'Cy');
  const dee = await newMember(browser, 'Dee');

  const adminUrl = await createRoom(ana.page, { name: 'Ana', ask: true });
  expect(hashParam(adminUrl, 'ask')).toBe('1');
  await expect(ana.page.locator('.ask-badge')).toBeVisible({ timeout: 10000 });
  const invite = inviteFrom(adminUrl);

  // The join screen says an admin decides; entering is asking.
  await bo.page.goto(invite);
  await expect(bo.page.locator('.ask-room-hint')).toBeVisible();
  await expect(bo.page.locator('#enter-room-btn')).toHaveText('Ask to join');
  await askToJoin(bo.page, invite, 'Bo');
  await expect(bo.page.locator('.room-waiting')).toContainText('Bo');

  // Nothing happens without the admin's click.
  await expect(joinPrompt(ana.page, 'Bo')).toBeVisible({ timeout: 15000 });
  await expect(joinPrompt(ana.page, 'Bo')).toContainText('asks to join the room');
  await ana.page.waitForTimeout(3000);
  await expect(bo.page.locator('.room-waiting')).toBeVisible();
  await expect(ana.page.locator('.member-row')).toHaveCount(1);

  await joinPrompt(ana.page, 'Bo').locator('.join-admit-btn').click();
  await expect(joinPrompt(ana.page, 'Bo')).toHaveCount(0);
  await expectDirectMesh(ana.page, ['Ana', 'Bo'], 'Ana');
  await expectDirectMesh(bo.page, ['Ana', 'Bo'], 'Bo');
  await expect(bo.page.locator('.ask-badge')).toBeVisible();
  await sendMessage(bo.page, 'let in by Ana');
  await expect(ana.page.locator('.message-row', { hasText: 'let in by Ana' })).toBeVisible({ timeout: 10000 });
  // What opened the room for Bo is in RAM only: its address is still the invite.
  expect(bo.page.url()).toBe(invite);
  await expectNoStorage(bo.page);

  // Cy asks: only the admin is asked, and declines.
  await askToJoin(cy.page, invite, 'Cy');
  await expect(joinPrompt(ana.page, 'Cy')).toBeVisible({ timeout: 15000 });
  await expect(bo.page.locator('.join-prompt')).toHaveCount(0);
  await joinPrompt(ana.page, 'Cy').locator('.join-decline-btn').click();
  await expect(cy.page.locator('.room-declined')).toBeVisible({ timeout: 15000 });
  await expect(ana.page.locator('.join-prompt')).toHaveCount(0);

  // Without the waiting-room flag the same link leads to another, empty room.
  await joinRoom(dee.page, invite.replace('&ask=1', ''), 'Dee');
  await dee.page.waitForTimeout(4000);
  await expect(dee.page.locator('.member-row')).toHaveCount(1);
  await expect(ana.page.locator('.member-row')).toHaveCount(2);
  await expect(ana.page.locator('.join-prompt')).toHaveCount(0);

  for (const m of [ana, bo, cy, dee]) await m.context.close();
});

test('a reload asks again, the admin link walks in, and a new link moves the door', async ({ browser }) => {
  test.setTimeout(120000);
  const ana = await newMember(browser, 'Ana');
  const ann = await newMember(browser, 'Ann');
  const bo = await newMember(browser, 'Bo');
  const cy = await newMember(browser, 'Cy');

  const adminUrl = await createRoom(ana.page, { name: 'Ana', ask: true });
  const invite = inviteFrom(adminUrl);
  await askToJoin(bo.page, invite, 'Bo');
  await joinPrompt(ana.page, 'Bo').locator('.join-admit-btn').click({ timeout: 15000 });
  await expectDirectMesh(bo.page, ['Ana', 'Bo'], 'Bo');

  // Nothing about the admission survives a reload: Bo is a newcomer again.
  await bo.page.reload();
  await askToJoin(bo.page, invite, 'Bo again');
  await joinPrompt(ana.page, 'Bo again').locator('.join-admit-btn').click({ timeout: 15000 });
  await expectDirectMesh(bo.page, ['Ana', 'Bo again'], 'Bo again');

  // The admin link opens the room by itself.
  await joinRoom(ann.page, adminUrl, 'Ann');
  await expectDirectMesh(ann.page, ['Ana', 'Ann', 'Bo again'], 'Ann');
  await expect(ana.page.locator('.join-prompt')).toHaveCount(0);

  // A new link: members follow without asking again, and the old invite's door is closed.
  ana.page.once('dialog', (dialog) => dialog.accept());
  await ana.page.locator('#rotate-link-btn').click();
  for (const [m, n] of [[ana, 'Ana'], [ann, 'Ann'], [bo, 'Bo again']]) {
    await expect(m.page.locator('.system-notice', { hasText: 'The admin moved the room to a new link' })).toBeVisible({ timeout: 15000 });
    await expectDirectMesh(m.page, ['Ana', 'Ann', 'Bo again'], n);
  }
  expect(hashParam(ana.page.url(), 'ask')).toBe('1');
  await sendMessage(bo.page, 'still in after the new link');
  await expect(ana.page.locator('.message-row', { hasText: 'still in after the new link' })).toBeVisible({ timeout: 10000 });

  await askToJoin(cy.page, invite, 'Cy');
  await cy.page.waitForTimeout(8000);
  await expect(ana.page.locator('.join-prompt')).toHaveCount(0);
  await expect(ann.page.locator('.join-prompt')).toHaveCount(0);
  await expect(cy.page.locator('.room-waiting')).toBeVisible();

  // The new invite works, and either admin can answer; the other's prompt goes away.
  const newInvite = inviteFrom(ana.page.url());
  // A link that differs only after the # doesn't reload an open tab: leave the page first.
  await cy.page.goto('about:blank');
  await askToJoin(cy.page, newInvite, 'Cy');
  await expect(joinPrompt(ana.page, 'Cy')).toBeVisible({ timeout: 15000 });
  await joinPrompt(ann.page, 'Cy').locator('.join-admit-btn').click({ timeout: 15000 });
  await expectDirectMesh(cy.page, ['Ana', 'Ann', 'Bo again', 'Cy'], 'Cy');
  await expect(ana.page.locator('.join-prompt')).toHaveCount(0, { timeout: 10000 });

  for (const m of [ana, ann, bo, cy]) await m.context.close();
});

test('with a password the door needs it too; a request goes away with its tab', async ({ browser }) => {
  test.setTimeout(90000);
  const ana = await newMember(browser, 'Ana');
  const bo = await newMember(browser, 'Bo');
  const cy = await newMember(browser, 'Cy');
  const dee = await newMember(browser, 'Dee');

  const adminUrl = await createRoom(ana.page, { name: 'Ana', ask: true, password: 'correct horse' });
  const invite = inviteFrom(adminUrl);

  // The link without the password doesn't even reach the door.
  await askToJoin(bo.page, invite, 'Bo', { password: 'wrong horse' });
  await askToJoin(cy.page, invite, 'Cy', { password: 'correct horse' });
  await expect(joinPrompt(ana.page, 'Cy')).toBeVisible({ timeout: 20000 });
  await expect(joinPrompt(ana.page, 'Bo')).toHaveCount(0);

  // Cy gives up: the request disappears by itself.
  await cy.context.close();
  await expect(ana.page.locator('.join-prompt')).toHaveCount(0, { timeout: 30000 });

  await askToJoin(dee.page, invite, 'Dee', { password: 'correct horse' });
  await joinPrompt(ana.page, 'Dee').locator('.join-admit-btn').click({ timeout: 20000 });
  await expectDirectMesh(dee.page, ['Ana', 'Dee'], 'Dee');
  await expect(bo.page.locator('.room-waiting')).toBeVisible();

  for (const m of [ana, bo, dee]) await m.context.close();
});

test('the member who takes over as admin answers the door', async ({ browser }) => {
  test.setTimeout(120000);
  const ana = await newMember(browser, 'Ana');
  const bo = await newMember(browser, 'Bo');
  const cy = await newMember(browser, 'Cy');
  const dee = await newMember(browser, 'Dee');

  const adminUrl = await createRoom(ana.page, { name: 'Ana', ask: true });
  const invite = inviteFrom(adminUrl);
  for (const [m, n] of [[bo, 'Bo'], [cy, 'Cy']]) {
    await askToJoin(m.page, invite, n);
    await joinPrompt(ana.page, n).locator('.join-admit-btn').click({ timeout: 15000 });
    await expectDirectMesh(m.page, n === 'Bo' ? ['Ana', 'Bo'] : ['Ana', 'Bo', 'Cy'], n);
  }
  // Time for the heir (Bo, the longest present) to be handed the secret.
  await ana.page.waitForTimeout(4000);
  await ana.page.locator('#wipe-session-btn').click();
  await expect(bo.page.locator('.system-notice', { hasText: 'Bo is now an admin' })).toBeVisible({ timeout: 40000 });

  await askToJoin(dee.page, invite, 'Dee');
  await expect(joinPrompt(bo.page, 'Dee')).toBeVisible({ timeout: 20000 });
  await expect(cy.page.locator('.join-prompt')).toHaveCount(0);
  await joinPrompt(bo.page, 'Dee').locator('.join-admit-btn').click();
  await expectDirectMesh(dee.page, ['Bo', 'Cy', 'Dee'], 'Dee');

  for (const m of [ana, bo, cy, dee]) await m.context.close();
});
