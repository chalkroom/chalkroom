import { test, expect } from '@playwright/test';
import { createRoom, expectDirectMesh, expectNoStorage, inviteFrom, joinRoom, memberRow, newMember } from './helpers.js';

test.describe.configure({ timeout: 120000 });

/** Open the verify dialog for `name` and return the pictures shown. */
async function codeFor(page, name) {
  await memberRow(page, name).locator('.verify-btn').click();
  await expect(page.locator('.verify-modal')).toBeVisible();
  return page.locator('.verify-emoji').allTextContents();
}

test('two members see the same code, a third sees another, and the mark lasts until a reload', async ({ browser }) => {
  const ana = await newMember(browser, 'Ana');
  const bo = await newMember(browser, 'Bo');
  const cy = await newMember(browser, 'Cy');
  const invite = inviteFrom(await createRoom(ana.page, { name: 'Ana' }));
  await joinRoom(bo.page, invite, 'Bo');
  await joinRoom(cy.page, invite, 'Cy');
  for (const [m, n] of [[ana, 'Ana'], [bo, 'Bo'], [cy, 'Cy']]) await expectDirectMesh(m.page, ['Ana', 'Bo', 'Cy'], n);

  // Nobody verifies themselves.
  await expect(memberRow(ana.page, 'Ana').locator('.verify-btn')).toHaveCount(0);

  const anaBo = await codeFor(ana.page, 'Bo');
  const boAna = await codeFor(bo.page, 'Ana');
  expect(anaBo).toHaveLength(7);
  expect(boAna).toEqual(anaBo);
  await expect(ana.page.locator('.verify-modal h3')).toHaveText('Verify Bo');

  // Cy with Ana: another code, so Cy can't pass for Bo.
  const cyAna = await codeFor(cy.page, 'Ana');
  expect(cyAna).not.toEqual(anaBo);
  await cy.page.locator('#verify-close-btn').click();
  await expect(memberRow(cy.page, 'Ana').locator('.verified-badge')).toHaveCount(0);

  // They match: marked on Ana's side only (Bo decides for himself).
  await ana.page.locator('#verify-match-btn').click();
  await expect(ana.page.locator('.verify-modal')).toHaveCount(0);
  await expect(memberRow(ana.page, 'Bo').locator('.verified-badge')).toBeVisible();
  await expect(memberRow(ana.page, 'Cy').locator('.verified-badge')).toHaveCount(0);
  await bo.page.locator('#verify-close-btn').click();
  await expect(memberRow(bo.page, 'Ana').locator('.verified-badge')).toHaveCount(0);

  // "They don't match" warns and takes the mark back.
  await memberRow(ana.page, 'Bo').locator('.verify-btn').click();
  await ana.page.locator('#verify-mismatch-btn').click();
  await expect(ana.page.locator('.verify-warning')).toContainText('someone else is using that name');
  await ana.page.locator('#verify-close-btn').click();
  await expect(memberRow(ana.page, 'Bo').locator('.verified-badge')).toHaveCount(0);

  // Verified again, then the admin rotates the link: same identities, same code, mark kept.
  await memberRow(ana.page, 'Bo').locator('.verify-btn').click();
  await ana.page.locator('#verify-match-btn').click();
  ana.page.once('dialog', (dialog) => dialog.accept());
  await ana.page.locator('#rotate-link-btn').click();
  for (const [m, n] of [[ana, 'Ana'], [bo, 'Bo'], [cy, 'Cy']]) {
    await expect(m.page.locator('.system-notice', { hasText: 'The admin moved the room to a new link' })).toBeVisible({ timeout: 15000 });
    await expectDirectMesh(m.page, ['Ana', 'Bo', 'Cy'], n);
  }
  await expect(memberRow(ana.page, 'Bo').locator('.verified-badge')).toBeVisible();
  expect(await codeFor(ana.page, 'Bo')).toEqual(anaBo);
  await ana.page.locator('#verify-close-btn').click();

  // Bo reloads: a new identity under the same name, unverified, with another code.
  const newInvite = inviteFrom(ana.page.url());
  await bo.page.goto('about:blank');
  await joinRoom(bo.page, newInvite, 'Bo');
  await expectDirectMesh(bo.page, ['Ana', 'Bo', 'Cy'], 'Bo');
  await expect(memberRow(ana.page, 'Bo')).toHaveCount(1, { timeout: 20000 });
  await expect(memberRow(ana.page, 'Bo').locator('.verified-badge')).toHaveCount(0);
  expect(await codeFor(ana.page, 'Bo')).not.toEqual(anaBo);

  await expectNoStorage(ana.page);
  for (const m of [ana, bo, cy]) await m.context.close();
});
