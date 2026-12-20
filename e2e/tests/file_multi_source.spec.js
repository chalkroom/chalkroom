import { test, expect } from '@playwright/test';
import { createRoom, expectDirectMesh, expectNoStorage, inviteFrom, joinRoom, newMember } from './helpers.js';

test.describe.configure({ timeout: 120000 });

const bytes = (length) => Buffer.from(Array.from({ length }, (_, i) => (i * 131 + (i >> 9) * 7 + (i >> 17)) & 255));

async function room(browser, names) {
  const members = [];
  for (const name of names) members.push(await newMember(browser, name));
  const invite = inviteFrom(await createRoom(members[0].page, { name: names[0] }));
  for (let i = 1; i < names.length; i++) await joinRoom(members[i].page, invite, names[i]);
  for (let i = 0; i < names.length; i++) await expectDirectMesh(members[i].page, names, names[i]);
  return members;
}

async function share(page, name, buffer) {
  await page.setInputFiles('#file-input-hidden', { name, mimeType: 'application/octet-stream', buffer });
  await expect(page.locator('.attachment-chip')).toContainText(name);
  await page.locator('footer.input-bar .send-btn').click();
  await expect(page.locator('.attachment-chip')).toHaveCount(0, { timeout: 20000 });
}

/** Download the room's file card in `page`: the bytes, and the page's log lines meanwhile. */
async function download(page, timeout = 60000) {
  const logs = [];
  const listen = (msg) => logs.push(msg.text());
  page.on('console', listen);
  await page.evaluate(() => { delete window.showSaveFilePicker; });
  const downloadPromise = page.waitForEvent('download', { timeout });
  await page.locator('.file-card .file-download-btn').click();
  const got = await downloadPromise;
  const chunks = [];
  for await (const chunk of await got.createReadStream()) chunks.push(chunk);
  page.off('console', listen);
  return { data: Buffer.concat(chunks), logs };
}

const mirrored = (page) => page.evaluate(() => window.__chalkroom.mirroredFiles());

test('a file held by two members is downloaded from both at once, byte-exact', async ({ browser }) => {
  const [ana, bo, cy] = await room(browser, ['Ana', 'Bo', 'Cy']);
  const content = bytes(20 * 1024 * 1024 + 12345);
  await share(ana.page, 'big.bin', content);

  // Nobody else holds it yet: Bo gets all of it from Ana, as before.
  const first = await download(bo.page);
  expect(Buffer.compare(first.data, content)).toBe(0);
  expect(first.logs.some((line) => /from 1 members/.test(line))).toBe(true);
  await expect.poll(() => mirrored(bo.page)).toHaveLength(1);
  await expect(cy.page.locator('.file-copies')).toHaveText('+1 copies', { timeout: 10000 });

  // Cy asks both: a range each, put back in order.
  const second = await download(cy.page);
  expect(second.data.length).toBe(content.length);
  expect(Buffer.compare(second.data, content)).toBe(0);
  expect(second.logs.some((line) => /from 2 members/.test(line))).toBe(true);
  await expect(cy.page.locator('.file-card')).toContainText('Download complete');
  // Counted once on the sender's card, whoever sent the last range.
  await expect.poll(() => mirrored(cy.page)).toHaveLength(1);

  await expectNoStorage(cy.page);
  for (const m of [ana, bo, cy]) await m.context.close();
});

test('a slow holder is replaced instead of holding the download back', async ({ browser }) => {
  const [ana, bo, cy] = await room(browser, ['Ana', 'Bo', 'Cy']);
  const content = bytes(12 * 1024 * 1024);
  await share(ana.page, 'slow.bin', content);
  await download(bo.page);
  await expect(cy.page.locator('.file-copies')).toHaveText('+1 copies', { timeout: 10000 });

  // Ana now sends a chunk every 400 ms: her first range alone would take 25 s.
  await ana.page.evaluate(() => window.__chalkroom.throttleUploads(400));
  const started = Date.now();
  const got = await download(cy.page, 40000);
  expect(Buffer.compare(got.data, content)).toBe(0);
  expect(Date.now() - started).toBeLessThan(20000);
  expect(got.logs.some((line) => /asking another member for those chunks/.test(line))).toBe(true);
  for (const m of [ana, bo, cy]) await m.context.close();
});

test('a holder that sends other bytes costs one download; the next one skips it', async ({ browser }) => {
  const [ana, bo, cy] = await room(browser, ['Ana', 'Bo', 'Cy']);
  const content = bytes(9 * 1024 * 1024);
  await share(ana.page, 'checked.bin', content);
  await download(bo.page);
  await expect(cy.page.locator('.file-copies')).toHaveText('+1 copies', { timeout: 10000 });
  await bo.page.evaluate(() => window.__chalkroom.corruptMirrors(true));

  let downloads = 0;
  cy.page.on('download', () => { downloads += 1; });
  await cy.page.evaluate(() => { delete window.showSaveFilePicker; });
  await cy.page.locator('.file-card .file-download-btn').click();
  await expect(cy.page.locator('.toast')).toHaveText("The file received doesn't match the original: discarded. Try again.", { timeout: 30000 });
  expect(downloads).toBe(0);
  expect(await mirrored(cy.page)).toHaveLength(0);

  // Again: only the author is asked now (the card's hash is hers), and it is right.
  const again = await download(cy.page);
  expect(Buffer.compare(again.data, content)).toBe(0);
  expect(again.logs.some((line) => /from 1 members/.test(line))).toBe(true);
  for (const m of [ana, bo, cy]) await m.context.close();
});

test('a holder that leaves midway: the others send what it still owed', async ({ browser }) => {
  const [ana, bo, cy] = await room(browser, ['Ana', 'Bo', 'Cy']);
  const content = bytes(16 * 1024 * 1024);
  await share(ana.page, 'handover.bin', content);
  await download(bo.page);
  await expect(cy.page.locator('.file-copies')).toHaveText('+1 copies', { timeout: 10000 });
  for (const m of [ana, bo]) await m.page.evaluate(() => window.__chalkroom.throttleUploads(25));

  await cy.page.evaluate(() => { delete window.showSaveFilePicker; });
  const downloadPromise = cy.page.waitForEvent('download', { timeout: 60000 });
  await cy.page.locator('.file-card .file-download-btn').click();
  await expect(cy.page.locator('.file-card')).toContainText(/[1-9]\d?%/, { timeout: 15000 });
  await bo.context.close();
  const got = await downloadPromise;
  const chunks = [];
  for await (const chunk of await got.createReadStream()) chunks.push(chunk);
  expect(Buffer.compare(Buffer.concat(chunks), content)).toBe(0);
  for (const m of [ana, cy]) await m.context.close();
});
