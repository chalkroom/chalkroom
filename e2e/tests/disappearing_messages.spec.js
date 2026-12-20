import { test, expect } from '@playwright/test';
import { createRoom, expectDirectMesh, expectNoStorage, inviteFrom, joinRoom, memberRow, newMember, sendMessage, shareFile } from './helpers.js';

test.describe.configure({ timeout: 120000 });

test('the lifetime chosen at creation is in the link and shown to every member', async ({ browser }) => {
  const ana = await newMember(browser, 'Ana');
  const bo = await newMember(browser, 'Bo');
  await ana.page.goto('/');
  // Off by default: no ttl in the link, no badge.
  await expect(ana.page.locator('#ttl-select')).toHaveValue('0');
  const url = await createRoom(ana.page, { name: 'Ana', ttl: 300 });
  expect(url).toContain('ttl=300');
  await expect(ana.page.locator('.ttl-badge')).toHaveText('⏳ 5 min');
  await joinRoom(bo.page, inviteFrom(url), 'Bo');
  await expect(bo.page.locator('.ttl-badge')).toHaveText('⏳ 5 min');
  // Nothing goes early.
  await sendMessage(ana.page, 'stays for five minutes');
  await expect(bo.page.locator('.message-bubble', { hasText: 'stays for five minutes' })).toBeVisible();
  await bo.page.waitForTimeout(6000);
  await expect(bo.page.locator('.message-bubble', { hasText: 'stays for five minutes' })).toBeVisible();
  for (const m of [ana, bo]) await m.context.close();

  const plain = await newMember(browser, 'Cy');
  const plainUrl = await createRoom(plain.page, { name: 'Cy' });
  expect(plainUrl).not.toContain('ttl=');
  await expect(plain.page.locator('.ttl-badge')).toHaveCount(0);
  await plain.context.close();
});

test('messages, files and DMs go from every tab once their time is up, and newcomers never get them', async ({ browser }) => {
  const ana = await newMember(browser, 'Ana');
  const bo = await newMember(browser, 'Bo');
  const cy = await newMember(browser, 'Cy');
  // The form offers 5 minutes at least; the link itself allows 10 s, which a test can wait for.
  const admin = `${await createRoom(ana.page, { name: 'Ana' })}&ttl=12`;
  const invite = inviteFrom(admin);
  await ana.page.goto('about:blank');
  await joinRoom(ana.page, admin, 'Ana');
  await joinRoom(bo.page, invite, 'Bo');
  await expectDirectMesh(ana.page, ['Ana', 'Bo'], 'Ana');
  await expect(bo.page.locator('.ttl-badge')).toHaveText('⏳ 12 s');

  await sendMessage(ana.page, 'this will vanish');
  await shareFile(bo.page, 'secret.pdf', 'file bytes that go too');
  await memberRow(ana.page, 'Bo').locator('.dm-btn').click();
  await ana.page.locator('#dm-input').fill('a private word');
  await ana.page.locator('#dm-send-btn').click();
  await expect(ana.page.locator('#dm-panel .dm-line.self')).toContainText('a private word');
  await memberRow(bo.page, 'Ana').locator('.dm-btn').click();
  await expect(bo.page.locator('#dm-panel .dm-line.peer')).toContainText('a private word');
  for (const m of [ana, bo]) {
    await expect(m.page.locator('.message-bubble', { hasText: 'this will vanish' })).toBeVisible();
    await expect(m.page.locator('.file-card')).toContainText('secret.pdf');
  }

  // Time is up: gone on both sides, the DM too, without anyone doing anything.
  for (const m of [ana, bo]) {
    await expect(m.page.locator('.message-bubble', { hasText: 'this will vanish' })).toHaveCount(0, { timeout: 25000 });
    await expect(m.page.locator('.file-card')).toHaveCount(0, { timeout: 10000 });
    await expect(m.page.locator('#dm-panel .dm-line', { hasText: 'a private word' })).toHaveCount(0, { timeout: 10000 });
  }

  // A newer message is still there, and a newcomer gets that one only.
  await sendMessage(bo.page, 'fresh one');
  await expect(ana.page.locator('.message-bubble', { hasText: 'fresh one' })).toBeVisible();
  const old = await ana.page.evaluate(() => window.__chalkroom.exportEnvelope('fresh one'));
  expect(old).toBeTruthy();
  await joinRoom(cy.page, invite, 'Cy');
  await expectDirectMesh(cy.page, ['Ana', 'Bo', 'Cy'], 'Cy');
  await expect(cy.page.locator('.message-bubble', { hasText: 'fresh one' })).toBeVisible({ timeout: 10000 });
  await expect(cy.page.locator('.message-bubble', { hasText: 'this will vanish' })).toHaveCount(0);
  await expect(cy.page.locator('.file-card')).toHaveCount(0);

  // An old message handed over by a modified tab is refused by everyone.
  await expect(cy.page.locator('.message-bubble', { hasText: 'fresh one' })).toHaveCount(0, { timeout: 25000 });
  const anaPk = await ana.page.evaluate(() => window.__chalkroom.selfPubkey());
  await cy.page.evaluate(([pk, json]) => window.__chalkroom.injectEnvelope(pk, json), [anaPk, old]);
  await cy.page.waitForTimeout(1500);
  await expect(cy.page.locator('.message-bubble', { hasText: 'fresh one' })).toHaveCount(0);

  await expectNoStorage(ana.page);
  for (const m of [ana, bo, cy]) await m.context.close();
});
