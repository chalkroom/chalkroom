import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import zlib from 'node:zlib';
import { test, expect } from '@playwright/test';
import { createRoom, expectDirectMesh, expectNoStorage, inviteFrom, joinRoom, newMember } from './helpers.js';

test.describe.configure({ timeout: 120000 });

const REPORT = Buffer.from('Quarterly report\n' + 'R'.repeat(300000));
const BINARY = Buffer.from(Array.from({ length: 200000 }, (_, i) => (i * 31 + (i >> 8)) & 255));

const made = [];
test.afterAll(() => {
  for (const base of made) fs.rmSync(base, { recursive: true, force: true });
});

function makeFolder(name, files) {
  const base = fs.mkdtempSync(path.join(os.tmpdir(), 'chalkroom-zip-'));
  made.push(base);
  const root = path.join(base, name);
  for (const [relative, content] of Object.entries(files)) {
    const target = path.join(root, relative);
    fs.mkdirSync(path.dirname(target), { recursive: true });
    fs.writeFileSync(target, content);
  }
  return root;
}

async function room(browser, names, init) {
  const members = [];
  for (const name of names) members.push(await newMember(browser, name));
  if (init) await init(members);
  const invite = inviteFrom(await createRoom(members[0].page, { name: names[0] }));
  for (let i = 1; i < names.length; i++) await joinRoom(members[i].page, invite, names[i]);
  for (let i = 0; i < names.length; i++) await expectDirectMesh(members[i].page, names, names[i]);
  return members;
}

async function shareFolder(page, dir) {
  await page.setInputFiles('#folder-input-hidden', dir);
  await expect(page.locator('.folder-chip')).toContainText(path.basename(dir));
  await page.locator('footer.input-bar .send-btn').click();
  await expect(page.locator('.folder-chip')).toHaveCount(0);
}

/** Read a zip through its table of contents, checking every record on the way: name → bytes. */
function readZip(zip) {
  const end = zip.length - 22;
  expect(zip.readUInt32LE(end)).toBe(0x06054b50);
  const count = zip.readUInt16LE(end + 10);
  let at = zip.readUInt32LE(end + 16);
  expect(at + zip.readUInt32LE(end + 12)).toBe(end);
  const entries = new Map();
  for (let i = 0; i < count; i++) {
    expect(zip.readUInt32LE(at)).toBe(0x02014b50);
    expect(zip.readUInt16LE(at + 10)).toBe(0); // stored
    const crc = zip.readUInt32LE(at + 16);
    const size = zip.readUInt32LE(at + 24);
    const nameLength = zip.readUInt16LE(at + 28);
    const extraLength = zip.readUInt16LE(at + 30);
    const local = zip.readUInt32LE(at + 42);
    const name = zip.subarray(at + 46, at + 46 + nameLength).toString('utf-8');
    expect(zip.readUInt32LE(local)).toBe(0x04034b50);
    expect(zip.subarray(local + 30, local + 30 + nameLength).toString('utf-8')).toBe(name);
    const start = local + 30 + nameLength + zip.readUInt16LE(local + 28);
    const data = zip.subarray(start, start + size);
    expect(zlib.crc32(data)).toBe(crc);
    entries.set(name, data);
    at += 46 + nameLength + extraLength;
  }
  expect(at).toBe(end);
  return entries;
}

test('a folder downloads as one zip: every file byte-exact, directories kept, nothing hidden', async ({ browser }) => {
  const [ana, bo] = await room(browser, ['Ana', 'Bo']);
  const files = {
    'notes.txt': Buffer.from('packing list'),
    'report.pdf': REPORT,
    'photos/beach.bin': BINARY,
    'photos/raw/ünï côdé.txt': Buffer.from('deep'),
    'empty.txt': Buffer.alloc(0),
  };
  // More files than one listing page holds.
  for (let i = 0; i < 230; i++) files[`many/f${String(i).padStart(3, '0')}.txt`] = Buffer.from(`file ${i}`);
  const dir = makeFolder('Trip', { ...files, '.env': 'SECRET=1', '.git/config': 'hidden directory' });
  await shareFolder(ana.page, dir);

  const card = bo.page.locator('.folder-card');
  // Browsing is still there, next to the zip.
  await expect(card.locator('.folder-browse-btn')).toBeVisible();
  // The sharer has no zip of their own folder.
  await expect(ana.page.locator('.folder-card .folder-zip-btn')).toHaveCount(0);

  // This browser has no save picker: the archive is built in RAM and handed to downloads.
  await bo.page.evaluate(() => { delete window.showSaveFilePicker; });
  const downloadPromise = bo.page.waitForEvent('download', { timeout: 90000 });
  await card.locator('.folder-zip-btn').click();
  const download = await downloadPromise;
  expect(download.suggestedFilename()).toBe('Trip.zip');
  const chunks = [];
  for await (const chunk of await download.createReadStream()) chunks.push(chunk);
  const entries = readZip(Buffer.concat(chunks));

  for (const [relative, content] of Object.entries(files)) {
    const got = entries.get(`Trip/${relative}`);
    expect(got, relative).toBeTruthy();
    expect(Buffer.compare(got, content), relative).toBe(0);
  }
  for (const directory of ['Trip/photos/', 'Trip/photos/raw/', 'Trip/many/']) expect(entries.has(directory)).toBe(true);
  expect([...entries.keys()].filter((name) => name.includes('.env') || name.includes('.git'))).toEqual([]);
  expect(entries.size).toBe(Object.keys(files).length + 3);

  await expect(card.locator('.folder-zip-status')).toHaveAttribute('data-phase', 'done');
  await expect(card.locator('.folder-zip-status')).toContainText(`Zip saved: ${Object.keys(files).length} files`);
  await expect(card.locator('.folder-zip-skipped')).toHaveCount(0);
  // And it can be asked for again.
  await expect(card.locator('.folder-zip-btn')).toBeEnabled();

  await expectNoStorage(bo.page);
  for (const m of [ana, bo]) await m.context.close();
});

test('with a save picker the zip is written straight to the chosen file, from the folder browser too', async ({ browser }) => {
  // The real picker can't be driven by a test: it hands out a file in the origin-private
  // file system instead (test only; chalkroom itself stores nothing).
  const [ana, bo] = await room(browser, ['Ana', 'Bo'], async ([, bo]) => {
    await bo.context.addInitScript(() => {
      window.showSaveFilePicker = async ({ suggestedName }) => {
        window.__pickedName = suggestedName;
        const root = await navigator.storage.getDirectory();
        return root.getFileHandle('picked.zip', { create: true });
      };
    });
  });
  const files = { 'a.txt': Buffer.from('first'), 'sub/b.bin': BINARY, 'sub/c.pdf': REPORT };
  await shareFolder(ana.page, makeFolder('Docs', files));

  await bo.page.locator('.folder-card .folder-browse-btn').click();
  const browser_ = bo.page.locator('.folder-browser');
  await expect(browser_.locator('.folder-entry')).toHaveCount(2);
  await browser_.locator('.folder-zip-btn').click();
  await expect(browser_.locator('.folder-zip-status')).toHaveAttribute('data-phase', 'done', { timeout: 60000 });
  await expect(bo.page.locator('.folder-card .folder-zip-status')).toContainText('Zip saved: 3 files');
  expect(await bo.page.evaluate(() => window.__pickedName)).toBe('Docs.zip');

  const bytes = await bo.page.evaluate(async () => {
    const root = await navigator.storage.getDirectory();
    const file = await (await root.getFileHandle('picked.zip')).getFile();
    return Array.from(new Uint8Array(await file.arrayBuffer()));
  });
  const entries = readZip(Buffer.from(bytes));
  for (const [relative, content] of Object.entries(files)) {
    expect(Buffer.compare(entries.get(`Docs/${relative}`), content), relative).toBe(0);
  }
  expect(entries.has('Docs/sub/')).toBe(true);
  for (const m of [ana, bo]) await m.context.close();
});

test('a file that fails midway is cut out of a zip being written to disk', async ({ browser }) => {
  const [ana, bo] = await room(browser, ['Ana', 'Bo'], async ([, bo]) => {
    await bo.context.addInitScript(() => {
      window.showSaveFilePicker = async () => (await navigator.storage.getDirectory()).getFileHandle('cut.zip', { create: true });
    });
  });
  const files = {};
  for (let i = 0; i < 6; i++) files[`part${i}.bin`] = BINARY;
  await shareFolder(ana.page, makeFolder('Cut', files));
  await ana.page.evaluate(() => window.__chalkroom.throttleUploads(150));
  const card = bo.page.locator('.folder-card');
  await card.locator('.folder-zip-btn').click();
  await expect(card.locator('.folder-zip-status')).toContainText(/Zipping: [1-4] of 6 files/, { timeout: 30000 });
  // The sharer stops while a file is half written: the stream is cut back to before it.
  await ana.page.locator('.folder-card .file-withdraw-btn').click();
  await expect.poll(async () => bo.page.evaluate(async () => {
    try {
      const file = await (await (await navigator.storage.getDirectory()).getFileHandle('cut.zip')).getFile();
      return file.size;
    } catch { return 0; }
  }), { timeout: 30000 }).toBeGreaterThan(0);
  const bytes = await bo.page.evaluate(async () => {
    const file = await (await (await navigator.storage.getDirectory()).getFileHandle('cut.zip')).getFile();
    return Array.from(new Uint8Array(await file.arrayBuffer()));
  });
  const entries = readZip(Buffer.from(bytes));
  expect(entries.size).toBeGreaterThanOrEqual(1);
  expect(entries.size).toBeLessThan(6);
  for (const [, data] of entries) expect(Buffer.compare(data, BINARY)).toBe(0);
  // Nothing but the whole entries and the table of contents is in the file.
  const expected = [...entries.keys()].reduce((sum, name) => sum + 30 + name.length + BINARY.length + 16 + 46 + name.length, 22);
  expect(bytes.length).toBe(expected);
  for (const m of [ana, bo]) await m.context.close();
});

test('a zip can be cancelled, and one cut short by Stop sharing keeps the files it has', async ({ browser }) => {
  const [ana, bo] = await room(browser, ['Ana', 'Bo']);
  const files = {};
  for (let i = 0; i < 6; i++) files[`part${i}.bin`] = BINARY;
  await shareFolder(ana.page, makeFolder('Slow', files));
  await bo.page.evaluate(() => { delete window.showSaveFilePicker; });
  await ana.page.evaluate(() => window.__chalkroom.throttleUploads(150));
  const card = bo.page.locator('.folder-card');

  // Cancel: nothing is handed over, the button is back.
  let downloads = 0;
  bo.page.on('download', () => { downloads += 1; });
  await card.locator('.folder-zip-btn').click();
  await expect(card.locator('.folder-zip-status')).toHaveAttribute('data-phase', 'downloading', { timeout: 15000 });
  await expect(card.locator('.folder-zip-status')).toContainText('of 6 files');
  await card.locator('.folder-zip-cancel').click();
  await expect(card.locator('.folder-zip-status')).toHaveCount(0);
  await expect(card.locator('.folder-zip-btn')).toBeEnabled();
  await bo.page.waitForTimeout(1500);
  expect(downloads).toBe(0);

  // Again, and the sharer stops sharing once the first file is in: a valid zip of what arrived.
  const downloadPromise = bo.page.waitForEvent('download', { timeout: 60000 });
  await card.locator('.folder-zip-btn').click();
  await expect(card.locator('.folder-zip-status')).toContainText(/Zipping: [1-4] of 6 files/, { timeout: 30000 });
  await ana.page.locator('.folder-card .file-withdraw-btn').click();
  const download = await downloadPromise;
  const chunks = [];
  for await (const chunk of await download.createReadStream()) chunks.push(chunk);
  const entries = readZip(Buffer.concat(chunks));
  expect(entries.size).toBeGreaterThanOrEqual(1);
  expect(entries.size).toBeLessThan(6);
  for (const [name, data] of entries) {
    expect(name).toMatch(/^Slow\/part\d\.bin$/);
    expect(Buffer.compare(data, BINARY)).toBe(0);
  }
  for (const m of [ana, bo]) await m.context.close();
});
