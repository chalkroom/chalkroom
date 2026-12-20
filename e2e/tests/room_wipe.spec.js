import { test, expect } from '@playwright/test';
import {
  createRoom,
  expectDirectMesh,
  expectNoStorage,
  inviteFrom,
  joinRoom,
  memberRow,
  newMember,
  sendMessage,
  shareFile,
} from './helpers.js';

// ☢️ Wipe for Everyone: an admin ends the room; every member who gets the signed wipe erases
// its copy of the conversation and leaves. Best effort (members out of reach for good keep
// theirs).
test.describe.configure({ timeout: 150000 });

const selfKey = (page) => page.evaluate(() => window.__chalkroom.selfPubkey());
const freeze = (member) => member.page.evaluate(() => window.__chalkroom.simulateFreeze());
const resume = (member, pausedMs = 60000) => member.page.evaluate((ms) => window.__chalkroom.simulateResume(ms), pausedMs);

async function room(browser, names) {
  const members = [];
  for (const name of names) members.push(await newMember(browser, name));
  const adminUrl = await createRoom(members[0].page, { name: names[0] });
  const invite = inviteFrom(adminUrl);
  for (let i = 1; i < names.length; i++) {
    await joinRoom(members[i].page, invite, names[i]);
    await expectDirectMesh(members[0].page, names.slice(0, i + 1), names[0]);
  }
  for (let i = 0; i < names.length; i++) await expectDirectMesh(members[i].page, names, names[i]);
  return { members, invite };
}

async function expectWiped(page) {
  await expect(page.locator('.room-wiped')).toBeVisible({ timeout: 20000 });
  await expect(page.locator('.room-wiped')).toContainText('This room was wiped');
  await expect(page.locator('.message-row')).toHaveCount(0);
  await expect(page.locator('#wipe-room-btn')).toHaveCount(0);
  await expectNoStorage(page);
}

test('an admin wipes the room: every member loses the chat and leaves, nothing is left to sync', async ({ browser }) => {
  const { members: [ana, bo, cy], invite } = await room(browser, ['Ana', 'Bo', 'Cy']);

  // Two buttons for the admin; members only have their own wipe.
  await expect(ana.page.locator('#wipe-room-btn')).toBeVisible();
  await expect(ana.page.locator('#wipe-session-btn')).toBeVisible();
  for (const m of [bo, cy]) {
    await expect(m.page.locator('#wipe-room-btn')).toHaveCount(0);
    await expect(m.page.locator('#wipe-session-btn')).toBeVisible();
  }

  await sendMessage(bo.page, 'A secret from Bo');
  await shareFile(cy.page, 'plans.pdf', 'the plans', 'see attached');
  for (const m of [ana, bo, cy]) {
    await expect(m.page.locator('.message-row', { hasText: 'A secret from Bo' })).toBeVisible();
    await expect(m.page.locator('.message-row', { hasText: 'plans.pdf' })).toBeVisible();
  }

  // Declining the confirmation changes nothing.
  ana.page.once('dialog', (dialog) => dialog.dismiss());
  await ana.page.locator('#wipe-room-btn').click();
  await sendMessage(ana.page, 'Still here');
  await expect(cy.page.locator('.message-row', { hasText: 'Still here' })).toBeVisible();

  let question = '';
  ana.page.once('dialog', (dialog) => {
    question = dialog.message();
    dialog.accept();
  });
  await ana.page.locator('#wipe-room-btn').click();
  for (const m of [ana, bo, cy]) await expectWiped(m.page);
  expect(question).toContain("can't be undone");

  // Nobody holds the conversation any more: whoever enters with the link once the members
  // have left (they stay a moment to pass the wipe on) finds an empty room.
  await ana.page.waitForTimeout(2500);
  const dee = await newMember(browser, 'Dee');
  await joinRoom(dee.page, invite, 'Dee');
  await expect(dee.page.locator('.member-row')).toHaveCount(1);
  await dee.page.waitForTimeout(3000);
  await expect(dee.page.locator('.member-row')).toHaveCount(1);
  await expect(dee.page.locator('.message-row')).toHaveCount(0);

  // Back to the start from the wiped screen.
  await bo.page.locator('#wiped-back-btn').click();
  await expect(bo.page.locator('#create-room-btn')).toBeVisible();

  for (const m of [ana, bo, cy, dee]) await m.context.close();
});

test('the wipe reaches a member without a direct link to the admin', async ({ browser }) => {
  const { members: [ana, bo, cy] } = await room(browser, ['Ana', 'Bo', 'Cy']);
  const anaKey = await selfKey(ana.page);
  const cyKey = await selfKey(cy.page);
  await ana.page.evaluate((pk) => window.__chalkroom.blockPeer(pk), cyKey);
  await cy.page.evaluate((pk) => window.__chalkroom.blockPeer(pk), anaKey);
  await expect(memberRow(ana.page, 'Cy')).toHaveAttribute('data-link', 'via', { timeout: 15000 });
  await expect(memberRow(cy.page, 'Ana')).toHaveAttribute('data-link', 'via', { timeout: 15000 });

  await sendMessage(cy.page, 'Relayed secret');
  await expect(ana.page.locator('.message-row', { hasText: 'Relayed secret' })).toBeVisible({ timeout: 10000 });

  ana.page.once('dialog', (dialog) => dialog.accept());
  await ana.page.locator('#wipe-room-btn').click();
  for (const m of [ana, bo, cy]) await expectWiped(m.page);

  for (const m of [ana, bo, cy]) await m.context.close();
});

test('a member away during the wipe is wiped when it returns', async ({ browser }) => {
  const { members: [ana, bo, cy] } = await room(browser, ['Ana', 'Bo', 'Cy']);
  await sendMessage(ana.page, 'Before Cy went away');
  await expect(cy.page.locator('.message-row', { hasText: 'Before Cy went away' })).toBeVisible();

  await freeze(cy);
  for (const m of [ana, bo]) await expect(memberRow(m.page, 'Cy')).toHaveAttribute('data-link', 'away', { timeout: 20000 });

  ana.page.once('dialog', (dialog) => dialog.accept());
  await ana.page.locator('#wipe-room-btn').click();
  for (const m of [ana, bo]) await expectWiped(m.page);

  // Cy's tab was paused: it still shows the chat. Everyone has left by the time it is back:
  // it hears about the wipe on the relays, from the members who obeyed it.
  await ana.page.waitForTimeout(3000);
  await expect(cy.page.locator('.message-row', { hasText: 'Before Cy went away' })).toBeVisible();
  await resume(cy);
  await expectWiped(cy.page);

  for (const m of [ana, bo, cy]) await m.context.close();
});

test('a member back while the others are still leaving is wiped over its new link', async ({ browser }) => {
  const { members: [ana, bo, cy] } = await room(browser, ['Ana', 'Bo', 'Cy']);
  await sendMessage(ana.page, 'Before Cy went away');
  await expect(cy.page.locator('.message-row', { hasText: 'Before Cy went away' })).toBeVisible();

  await freeze(cy);
  for (const m of [ana, bo]) await expect(memberRow(m.page, 'Cy')).toHaveAttribute('data-link', 'away', { timeout: 20000 });

  ana.page.once('dialog', (dialog) => dialog.accept());
  await ana.page.locator('#wipe-room-btn').click();
  await resume(cy);
  for (const m of [ana, bo, cy]) await expectWiped(m.page);

  for (const m of [ana, bo, cy]) await m.context.close();
});

test('a member cannot wipe the room: a wipe from a non-admin is ignored', async ({ browser }) => {
  const { members: [ana, bo] } = await room(browser, ['Ana', 'Bo']);
  await sendMessage(ana.page, 'Stays put');
  await expect(bo.page.locator('.message-row', { hasText: 'Stays put' })).toBeVisible();

  // Bo signs a wipe itself (no button offers it): Ana checks the author against its roster.
  const sent = await bo.page.evaluate(() => window.__chalkroom.sendWipeUnchecked());
  expect(sent).toBe(true);
  await sendMessage(bo.page, 'After the attempt');
  await expect(ana.page.locator('.message-row', { hasText: 'After the attempt' })).toBeVisible();
  await expect(ana.page.locator('.room-wiped')).toHaveCount(0);
  await expect(ana.page.locator('.message-row', { hasText: 'Stays put' })).toBeVisible();
  await expect(bo.page.locator('.room-wiped')).toHaveCount(0);

  for (const m of [ana, bo]) await m.context.close();
});
