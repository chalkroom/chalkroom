import { test, expect } from '@playwright/test';
import { createRoom, downloadVia, expectDirectMesh, expectNoStorage, inviteFrom, joinRoom, newMember, shareFile } from './helpers.js';

test.describe.configure({ timeout: 120000 });

async function room(browser, names) {
  const members = [];
  for (const name of names) members.push(await newMember(browser, name));
  const invite = inviteFrom(await createRoom(members[0].page, { name: names[0] }));
  for (let i = 1; i < names.length; i++) await joinRoom(members[i].page, invite, names[i]);
  for (let i = 0; i < names.length; i++) await expectDirectMesh(members[i].page, names, names[i]);
  return { members, invite };
}

const mirrored = (page) => page.evaluate(() => window.__chalkroom.mirroredFiles());
const leave = (page) => page.locator('#wipe-session-btn').click();

test('a member who downloaded a file keeps serving it after its sender left', async ({ browser }) => {
  const { members: [ana, bo, cy], invite } = await room(browser, ['Ana', 'Bo', 'Cy']);
  const content = 'Mirrored report\n' + 'M'.repeat(200000) + '\nend';
  await shareFile(ana.page, 'report.pdf', content);

  // Nobody holds a copy yet.
  await expect(cy.page.locator('.file-card .file-download-btn')).toBeVisible({ timeout: 10000 });
  await expect(cy.page.locator('.file-copies')).toHaveCount(0);
  expect(await mirrored(bo.page)).toHaveLength(0);

  const got = await downloadVia(bo.page, bo.page.locator('.file-card'));
  expect(got.text).toBe(content);
  await expect.poll(() => mirrored(bo.page)).toHaveLength(1);
  await expect(cy.page.locator('.file-copies')).toHaveText('+1 copies', { timeout: 10000 });
  // The sender's own card doesn't count it as another sender's copy of its own file.
  await expect(ana.page.locator('.file-card')).toContainText('Received: 1');

  // The sender leaves: the card stays downloadable, from Bo.
  await leave(ana.page);
  await expectDirectMesh(cy.page, ['Bo', 'Cy'], 'Cy');
  await expect(cy.page.locator('.file-card .file-download-btn')).toBeVisible();
  await expect(cy.page.locator('.file-card')).not.toContainText('Sender left the room');
  const fromBo = await downloadVia(cy.page, cy.page.locator('.file-card'));
  expect(fromBo.name).toBe('report.pdf');
  expect(fromBo.text).toBe(content);
  await expect.poll(() => mirrored(cy.page)).toHaveLength(1);

  // A late joiner gets the card from history and the file from whoever holds it.
  const dee = await newMember(browser, 'Dee');
  await joinRoom(dee.page, invite, 'Dee');
  await expectDirectMesh(dee.page, ['Bo', 'Cy', 'Dee'], 'Dee');
  await expect(dee.page.locator('.file-card .file-download-btn')).toBeVisible({ timeout: 15000 });
  await expect(dee.page.locator('.file-copies')).toHaveText('+2 copies', { timeout: 10000 });
  const late = await downloadVia(dee.page, dee.page.locator('.file-card'));
  expect(late.text).toBe(content);

  // Once everyone holding it is gone, the card says so.
  await leave(bo.page);
  await leave(cy.page);
  const eve = await newMember(browser, 'Eve');
  await joinRoom(eve.page, invite, 'Eve');
  await expectDirectMesh(eve.page, ['Dee', 'Eve'], 'Eve');
  await expect(eve.page.locator('.file-card .file-download-btn')).toBeVisible({ timeout: 15000 });
  await leave(dee.page);
  await expect(eve.page.locator('.file-card')).toContainText('Sender left the room', { timeout: 15000 });

  await expectNoStorage(eve.page);
  for (const m of [ana, bo, cy, dee, eve]) await m.context.close();
});

test('a copy that was altered is discarded: only the bytes of the signed card are kept', async ({ browser }) => {
  const { members: [ana, bo, cy] } = await room(browser, ['Ana', 'Bo', 'Cy']);
  const content = 'Original\n' + 'O'.repeat(150000);
  await shareFile(ana.page, 'original.pdf', content);
  await downloadVia(bo.page, bo.page.locator('.file-card'));
  await expect.poll(() => mirrored(bo.page)).toHaveLength(1);
  await expect(cy.page.locator('.file-copies')).toHaveText('+1 copies', { timeout: 10000 });

  // Bo turns dishonest, and is Cy's only source.
  await bo.page.evaluate(() => window.__chalkroom.corruptMirrors(true));
  await leave(ana.page);
  await expectDirectMesh(cy.page, ['Bo', 'Cy'], 'Cy');
  await cy.page.evaluate(() => { delete window.showSaveFilePicker; });
  let downloads = 0;
  cy.page.on('download', () => { downloads += 1; });
  await cy.page.locator('.file-card .file-download-btn').click();
  await expect(cy.page.locator('.toast')).toHaveText("The file received doesn't match the original: discarded. Try again.", { timeout: 15000 });
  await expect(cy.page.locator('.file-card')).toContainText('interrupted', { ignoreCase: true });
  expect(downloads).toBe(0);
  expect(await mirrored(cy.page)).toHaveLength(0);

  for (const m of [ana, bo, cy]) await m.context.close();
});

test('a download moves on to another holder when its source leaves', async ({ browser }) => {
  const { members: [ana, bo, cy] } = await room(browser, ['Ana', 'Bo', 'Cy']);
  // 3 MB: 46 chunks.
  const content = 'Failover\n' + 'F'.repeat(3 * 1024 * 1024);
  await shareFile(ana.page, 'big.pdf', content);
  await downloadVia(bo.page, bo.page.locator('.file-card'));
  await expect.poll(() => mirrored(bo.page)).toHaveLength(1);

  // Cy pulls from the author (slowly), who leaves midway: Bo sends the rest.
  await ana.page.evaluate(() => window.__chalkroom.throttleUploads(150));
  await cy.page.evaluate(() => { delete window.showSaveFilePicker; });
  const downloadPromise = cy.page.waitForEvent('download', { timeout: 60000 });
  await cy.page.locator('.file-card .file-download-btn').click();
  await expect(cy.page.locator('.file-card .file-progress-fill')).toBeVisible({ timeout: 10000 });
  await cy.page.waitForTimeout(1500);
  const before = await bo.page.evaluate(() => window.__chalkroom.fileRequestsSent());
  await leave(ana.page);
  const download = await downloadPromise;
  const chunks = [];
  for await (const chunk of await download.createReadStream()) chunks.push(chunk);
  expect(Buffer.concat(chunks).toString('utf-8')).toBe(content);
  await expect(cy.page.locator('.file-card')).toContainText('Download complete');
  expect(await bo.page.evaluate(() => window.__chalkroom.fileRequestsSent())).toBe(before);

  for (const m of [ana, bo, cy]) await m.context.close();
});

test('copies follow a new link and are dropped when the sender withdraws the file', async ({ browser }) => {
  const { members: [ana, bo, cy] } = await room(browser, ['Ana', 'Bo', 'Cy']);
  const content = 'Carried\n' + 'C'.repeat(100000);
  await shareFile(ana.page, 'carried.pdf', content);
  await downloadVia(bo.page, bo.page.locator('.file-card'));
  await expect(cy.page.locator('.file-copies')).toHaveText('+1 copies', { timeout: 10000 });

  ana.page.once('dialog', (dialog) => dialog.accept());
  await ana.page.locator('#rotate-link-btn').click();
  for (const [m, n] of [[ana, 'Ana'], [bo, 'Bo'], [cy, 'Cy']]) {
    await expect(m.page.locator('.system-notice', { hasText: 'The admin moved the room to a new link' })).toBeVisible({ timeout: 15000 });
    await expectDirectMesh(m.page, ['Ana', 'Bo', 'Cy'], n);
  }
  await expect.poll(() => mirrored(bo.page)).toHaveLength(1);
  await expect(cy.page.locator('.file-copies')).toHaveText('+1 copies', { timeout: 10000 });

  // Withdrawn by its sender: nobody serves it any more.
  await ana.page.locator('.file-card .file-withdraw-btn').click();
  await expect(cy.page.locator('.file-card')).toContainText('withdrawn', { ignoreCase: true, timeout: 10000 });
  await expect.poll(() => mirrored(bo.page)).toHaveLength(0);
  await expect(cy.page.locator('.file-card .file-download-btn')).toHaveCount(0);

  for (const m of [ana, bo, cy]) await m.context.close();
});
