import { test, expect } from '@playwright/test';
import { createRoom, expectDirectMesh, expectNoStorage, inviteFrom, joinRoom, memberRow, newMember } from './helpers.js';

test.describe.configure({ timeout: 120000 });

const node = (page, name) => page.locator(`.mesh-member[data-name="${name}"]`);

test('the mesh map draws every member and link, and follows the room as it changes', async ({ browser }) => {
  const ana = await newMember(browser, 'Ana');
  const bo = await newMember(browser, 'Bo');
  const cy = await newMember(browser, 'Cy');
  const invite = inviteFrom(await createRoom(ana.page, { name: 'Ana' }));

  // Alone: one node, no links.
  await ana.page.locator('#mesh-map-btn').click();
  await expect(ana.page.locator('.mesh-modal')).toBeVisible();
  await expect(ana.page.locator('.mesh-member')).toHaveCount(1);
  await expect(ana.page.locator('.mesh-edge')).toHaveCount(0);
  await expect(ana.page.locator('.mesh-summary')).toHaveText('1 members · 0 of 0 direct links');

  // The open map follows the room: a full mesh of three has three links.
  await joinRoom(bo.page, invite, 'Bo');
  await joinRoom(cy.page, invite, 'Cy');
  for (const [m, n] of [[ana, 'Ana'], [bo, 'Bo'], [cy, 'Cy']]) await expectDirectMesh(m.page, ['Ana', 'Bo', 'Cy'], n);
  await expect(ana.page.locator('.mesh-member')).toHaveCount(3);
  await expect(ana.page.locator('.mesh-edge')).toHaveCount(3, { timeout: 15000 });
  await expect(ana.page.locator('.mesh-summary')).toHaveText('3 members · 3 of 3 direct links');
  await expect(node(ana.page, 'Ana')).toHaveAttribute('data-link', 'me');
  await expect(node(ana.page, 'Bo')).toHaveAttribute('data-link', 'direct');
  // The admin is marked, and so are the introducers (two of three members).
  await expect(node(ana.page, 'Ana').locator('.mesh-label')).toContainText('🔑');
  await expect(ana.page.locator('.mesh-introducer-ring')).toHaveCount(2);

  // Tapping a member highlights its links and says how we reach it.
  await node(ana.page, 'Bo').click();
  await expect(ana.page.locator('.mesh-edge-lit')).toHaveCount(2);
  await expect(ana.page.locator('.mesh-edge-dim')).toHaveCount(1);
  await expect(ana.page.locator('.mesh-detail')).toContainText('Bo');
  await expect(ana.page.locator('.mesh-detail')).toContainText('linked directly with you · 2 direct links');
  await ana.page.locator('.mesh-summary').click();
  await ana.page.mouse.move(0, 0);
  await expect(ana.page.locator('.mesh-edge-lit')).toHaveCount(0);
  await expect(ana.page.locator('.mesh-detail')).toHaveText('Tap a member to highlight their links.');

  // A pair that can't connect: the link disappears from everyone's map, Cy is reached through Bo.
  const anaKey = await ana.page.evaluate(() => window.__chalkroom.selfPubkey());
  const cyKey = await cy.page.evaluate(() => window.__chalkroom.selfPubkey());
  await ana.page.evaluate((pk) => window.__chalkroom.blockPeer(pk), cyKey);
  await cy.page.evaluate((pk) => window.__chalkroom.blockPeer(pk), anaKey);
  await expect(node(ana.page, 'Cy')).toHaveAttribute('data-link', 'via', { timeout: 15000 });
  await expect(ana.page.locator('.mesh-edge')).toHaveCount(2);
  await expect(ana.page.locator('.mesh-edge[data-mine="true"]')).toHaveCount(1);
  await expect(ana.page.locator('.mesh-summary')).toHaveText('3 members · 2 of 3 direct links');
  await node(ana.page, 'Cy').click();
  await expect(ana.page.locator('.mesh-detail')).toContainText('reached through Bo · 1 direct links');
  // Bo, in the middle, sees the same graph.
  await bo.page.locator('#mesh-map-btn').click();
  await expect(bo.page.locator('.mesh-edge')).toHaveCount(2, { timeout: 15000 });
  await expect(bo.page.locator('.mesh-edge[data-mine="true"]')).toHaveCount(2);

  // A member who leaves is gone from the map.
  await cy.page.locator('#wipe-session-btn').click();
  await expect(ana.page.locator('.mesh-member')).toHaveCount(2, { timeout: 15000 });
  await expect(ana.page.locator('.mesh-edge')).toHaveCount(1);

  // Nothing but names and link states: no address anywhere in the drawing.
  const text = await ana.page.locator('.mesh-modal').innerText();
  expect(text).not.toMatch(/\d+\.\d+\.\d+\.\d+/);
  await ana.page.locator('#mesh-close-btn').click();
  await expect(ana.page.locator('.mesh-modal')).toHaveCount(0);
  await expect(memberRow(ana.page, 'Bo')).toHaveAttribute('data-link', 'direct');
  await expectNoStorage(ana.page);

  for (const m of [ana, bo, cy]) await m.context.close();
});
