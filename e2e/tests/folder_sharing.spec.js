import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { test, expect } from '@playwright/test';
import { createRoom, downloadVia, expectDirectMesh, expectNoStorage, inviteFrom, joinRoom, newMember, sendMessage } from './helpers.js';

test.describe.configure({ timeout: 120000 });

// A 1×1 PNG.
const PNG = Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==', 'base64');
const REPORT = 'Quarterly report\n' + 'R'.repeat(150000);

const made = [];
test.afterAll(() => {
  for (const base of made) fs.rmSync(base, { recursive: true, force: true });
});

/** A folder on disk for the test: `files` maps paths inside it to their content. */
function makeFolder(name, files) {
  const base = fs.mkdtempSync(path.join(os.tmpdir(), 'chalkroom-folder-'));
  made.push(base);
  const root = path.join(base, name);
  for (const [relative, content] of Object.entries(files)) {
    const target = path.join(root, relative);
    fs.mkdirSync(path.dirname(target), { recursive: true });
    fs.writeFileSync(target, content);
  }
  return root;
}

async function room(browser, names) {
  const members = [];
  for (const name of names) members.push(await newMember(browser, name));
  const invite = inviteFrom(await createRoom(members[0].page, { name: names[0] }));
  for (let i = 1; i < names.length; i++) await joinRoom(members[i].page, invite, names[i]);
  for (let i = 0; i < names.length; i++) await expectDirectMesh(members[i].page, names, names[i]);
  return { members, invite };
}

/** Pick `dir` as the folder to share (the way browsers without a folder picker do) and send it. */
async function shareFolder(page, dir, caption) {
  await page.setInputFiles('#folder-input-hidden', dir);
  await expect(page.locator('.folder-chip')).toContainText(path.basename(dir));
  if (caption) await page.locator('footer.input-bar textarea').fill(caption);
  await page.locator('footer.input-bar .send-btn').click();
  await expect(page.locator('.folder-chip')).toHaveCount(0);
  await expect(page.locator('.staged-hint')).toHaveCount(0);
}

const entryNames = (page) => page.locator('.folder-browser .folder-entry').evaluateAll((rows) => rows.map((row) => row.dataset.name));
const entry = (page, name) => page.locator(`.folder-browser .folder-entry[data-name="${name}"]`);

test('a shared folder is one card; members browse it and pull single files, byte-exact', async ({ browser }) => {
  const { members: [ana, bo], invite } = await room(browser, ['Ana', 'Bo']);
  const dir = makeFolder('Trip', {
    'notes.txt': 'packing list',
    'report.pdf': REPORT,
    'photos/beach.png': PNG,
    'photos/raw/a.txt': 'deep',
    '.env': 'SECRET=1',
    '.git/config': 'hidden directory',
  });

  // The folder waits like a file: what it holds shows before anything is sent.
  await ana.page.setInputFiles('#folder-input-hidden', dir);
  await expect(ana.page.locator('.folder-chip')).toContainText('Trip');
  await expect(ana.page.locator('.folder-chip')).toContainText('4 files');
  // Picked this way the folder is read once: the chip says later changes won't be included.
  await expect(ana.page.locator('.folder-chip')).toHaveAttribute('data-live', 'false');
  await expect(ana.page.locator('.folder-chip .folder-snapshot-note')).toBeVisible();
  // And says it isn't sent yet, with Send marked as the next step.
  await expect(ana.page.locator('.staged-hint')).toBeVisible();
  await expect(ana.page.locator('footer.input-bar .send-btn')).toHaveClass(/attention/);
  await ana.page.locator('.folder-chip .btn-remove-attachment').click();
  await expect(ana.page.locator('.folder-chip')).toHaveCount(0);
  await expect(ana.page.locator('.staged-hint')).toHaveCount(0);
  await expect(ana.page.locator('footer.input-bar .send-btn')).not.toHaveClass(/attention/);
  await expect(bo.page.locator('.folder-card')).toHaveCount(0);

  await shareFolder(ana.page, dir, 'Holiday files');
  const anaCard = ana.page.locator('.folder-card');
  await expect(anaCard).toContainText('Trip');
  await expect(anaCard).toContainText('4 files');
  await expect(anaCard.locator('.file-withdraw-btn')).toBeVisible();
  await expect(anaCard.locator('.folder-browse-btn')).toHaveCount(0);

  const boCard = bo.page.locator('.folder-card');
  await expect(boCard).toContainText('Trip', { timeout: 10000 });
  await expect(boCard).toContainText('4 files');
  await expect(bo.page.locator('.chat-container')).toContainText('Holiday files');
  await expect(boCard.locator('.file-download-btn')).toHaveCount(0);

  // Directories first, then files by name; nothing hidden.
  await boCard.locator('.folder-browse-btn').click();
  await expect(bo.page.locator('.folder-browser')).toBeVisible();
  await expect.poll(() => entryNames(bo.page)).toEqual(['photos', 'notes.txt', 'report.pdf']);
  await expect(entry(bo.page, 'report.pdf')).toContainText('146.5 KB');

  // One file, pulled over the direct link like any shared file.
  const got = await downloadVia(bo.page, entry(bo.page, 'report.pdf'));
  expect(got.name).toBe('report.pdf');
  expect(got.text).toBe(REPORT);
  await expect(entry(bo.page, 'report.pdf')).toContainText('Download complete');

  // Down two directories and back up through the breadcrumbs.
  await entry(bo.page, 'photos').click();
  await expect.poll(() => entryNames(bo.page)).toEqual(['raw', 'beach.png']);
  await entry(bo.page, 'raw').click();
  await expect.poll(() => entryNames(bo.page)).toEqual(['a.txt']);
  expect((await downloadVia(bo.page, entry(bo.page, 'a.txt'))).text).toBe('deep');
  await bo.page.locator('.folder-crumb', { hasText: 'Trip' }).click();
  await expect.poll(() => entryNames(bo.page)).toEqual(['photos', 'notes.txt', 'report.pdf']);
  // What was downloaded is still marked.
  await expect(entry(bo.page, 'report.pdf')).toContainText('Download complete');

  // Someone who joins later gets the card from history and browses it from Ana.
  const cy = await newMember(browser, 'Cy');
  await joinRoom(cy.page, invite, 'Cy');
  await expectDirectMesh(cy.page, ['Ana', 'Bo', 'Cy'], 'Cy');
  const cyCard = cy.page.locator('.folder-card');
  await expect(cyCard).toContainText('Trip', { timeout: 15000 });
  await cyCard.locator('.folder-browse-btn').click();
  await expect.poll(() => entryNames(cy.page)).toEqual(['photos', 'notes.txt', 'report.pdf']);
  expect((await downloadVia(cy.page, entry(cy.page, 'notes.txt'))).text).toBe('packing list');
  await cy.page.keyboard.press('Escape');
  await expect(cy.page.locator('.folder-browser')).toHaveCount(0);

  // Stop sharing: every browser closes, the card says so, nothing more can be pulled.
  await anaCard.locator('.file-withdraw-btn').click();
  await expect(bo.page.locator('.folder-browser')).toHaveCount(0);
  for (const m of [ana, bo, cy]) {
    await expect(m.page.locator('.folder-card')).toContainText('Withdrawn by sender');
    await expect(m.page.locator('.folder-card .folder-browse-btn')).toHaveCount(0);
  }
  for (const m of [ana, bo, cy]) await expectNoStorage(m.page);
});

test('a large directory comes in pages', async ({ browser }) => {
  const { members: [ana, bo] } = await room(browser, ['Ana', 'Bo']);
  const files = {};
  for (let i = 0; i < 450; i++) files[`f${String(i).padStart(3, '0')}.txt`] = `file ${i}`;
  await shareFolder(ana.page, makeFolder('Many', files));

  await expect(bo.page.locator('.folder-card')).toContainText('450 files', { timeout: 10000 });
  await bo.page.locator('.folder-card .folder-browse-btn').click();
  const rows = bo.page.locator('.folder-browser .folder-entry');
  await expect(rows).toHaveCount(200);
  await bo.page.locator('.folder-more').click();
  await expect(rows).toHaveCount(400);
  await bo.page.locator('.folder-more').click();
  await expect(rows).toHaveCount(450);
  await expect(bo.page.locator('.folder-more')).toHaveCount(0);
  const names = await entryNames(bo.page);
  expect(names[0]).toBe('f000.txt');
  expect(names[449]).toBe('f449.txt');
  expect(new Set(names).size).toBe(450);
  expect((await downloadVia(bo.page, entry(bo.page, 'f449.txt'))).text).toBe('file 449');
});

test('a picture opens from its name, held in RAM; other files stay downloads', async ({ browser }) => {
  const { members: [ana, bo] } = await room(browser, ['Ana', 'Bo']);
  await shareFolder(ana.page, makeFolder('Pics', { 'dot.png': PNG, 'drawing.svg': '<svg xmlns="http://www.w3.org/2000/svg"/>', 'readme.txt': 'hi' }));

  await bo.page.locator('.folder-card .folder-browse-btn').click();
  await expect.poll(() => entryNames(bo.page)).toEqual(['dot.png', 'drawing.svg', 'readme.txt']);
  // Only allow-listed types open here (never SVG).
  await expect(entry(bo.page, 'dot.png').locator('.folder-entry-open')).toBeVisible();
  await expect(entry(bo.page, 'drawing.svg').locator('.folder-entry-open')).toHaveCount(0);
  await expect(entry(bo.page, 'readme.txt').locator('.folder-entry-open')).toHaveCount(0);

  await entry(bo.page, 'dot.png').locator('.folder-entry-open').click();
  const image = bo.page.locator('.media-viewer .media-viewer-image');
  await expect(image).toBeVisible({ timeout: 10000 });
  expect(await image.getAttribute('src')).toMatch(/^blob:/);
  expect(await bo.page.evaluate(() => window.__chalkroomMedia.heldMedia())).toHaveLength(1);
  // Esc closes the picture first, then the folder.
  await bo.page.keyboard.press('Escape');
  await expect(bo.page.locator('.media-viewer')).toHaveCount(0);
  await expect(bo.page.locator('.folder-browser')).toBeVisible();
  await bo.page.keyboard.press('Escape');
  await expect(bo.page.locator('.folder-browser')).toHaveCount(0);
  await expectNoStorage(bo.page);
});

test('a folder picked as a live handle shows new and changed files', async ({ browser }) => {
  const ana = await newMember(browser, 'Ana');
  const bo = await newMember(browser, 'Bo');
  // Chromium's folder picker can't be driven from a test: it hands over a directory of the
  // origin-private file system instead (test only; chalkroom itself stores nothing).
  await ana.context.addInitScript(() => {
    window.showDirectoryPicker = async () => {
      const root = await navigator.storage.getDirectory();
      return root.getDirectoryHandle('Live', { create: true });
    };
  });
  const write = (page, relative, text) => page.evaluate(async ([relative, text]) => {
    let dir = await (await navigator.storage.getDirectory()).getDirectoryHandle('Live', { create: true });
    const parts = relative.split('/');
    for (const part of parts.slice(0, -1)) dir = await dir.getDirectoryHandle(part, { create: true });
    const writable = await (await dir.getFileHandle(parts.at(-1), { create: true })).createWritable();
    await writable.write(text);
    await writable.close();
  }, [relative, text]);

  const invite = inviteFrom(await createRoom(ana.page, { name: 'Ana' }));
  await joinRoom(bo.page, invite, 'Bo');
  for (const m of [ana, bo]) await expectDirectMesh(m.page, ['Ana', 'Bo'], m === ana ? 'Ana' : 'Bo');
  await write(ana.page, 'a.txt', 'first');
  await write(ana.page, 'sub/b.txt', 'inside');
  await write(ana.page, '.hidden', 'no');

  await ana.page.locator('.folder-btn').click();
  await expect(ana.page.locator('.folder-chip')).toContainText('2 files');
  // A live handle is read again at every listing: no snapshot note.
  await expect(ana.page.locator('.folder-chip')).toHaveAttribute('data-live', 'true');
  await expect(ana.page.locator('.folder-chip .folder-snapshot-note')).toHaveCount(0);
  await ana.page.locator('footer.input-bar .send-btn').click();

  await bo.page.locator('.folder-card .folder-browse-btn').click();
  await expect.poll(() => entryNames(bo.page)).toEqual(['sub', 'a.txt']);
  expect((await downloadVia(bo.page, entry(bo.page, 'a.txt'))).text).toBe('first');

  // A new file and a changed one: there after a reload of the listing.
  await write(ana.page, 'new.txt', 'just added');
  await write(ana.page, 'a.txt', 'second version');
  await bo.page.locator('.folder-reload').click();
  await expect.poll(() => entryNames(bo.page)).toEqual(['sub', 'a.txt', 'new.txt']);
  expect((await downloadVia(bo.page, entry(bo.page, 'new.txt'))).text).toBe('just added');
  expect((await downloadVia(bo.page, entry(bo.page, 'a.txt'))).text).toBe('second version');
  await entry(bo.page, 'sub').click();
  await expect.poll(() => entryNames(bo.page)).toEqual(['b.txt']);
});

test('a dropped folder is staged as one folder, next to dropped files', async ({ browser }) => {
  const { members: [ana, bo] } = await room(browser, ['Ana', 'Bo']);
  // A synthetic drop: one loose file and one directory entry, as Firefox and Safari hand
  // them over (no file system handles).
  await ana.page.evaluate(() => {
    const file = (name, text) => new File([text], name, { type: 'text/plain' });
    const fileEntry = (name, text) => ({ name, isDirectory: false, isFile: true, file: (ok) => ok(file(name, text)) });
    const dirEntry = (name, children) => ({
      name,
      isDirectory: true,
      isFile: false,
      createReader: () => {
        let done = false;
        return { readEntries: (ok) => { ok(done ? [] : children); done = true; } };
      },
    });
    const tree = dirEntry('Dropped', [fileEntry('one.txt', '1'), fileEntry('.secret', 'x'), dirEntry('inner', [fileEntry('two.txt', '22')])]);
    const loose = file('loose.txt', 'loose');
    const items = [
      { kind: 'file', webkitGetAsEntry: () => tree, getAsFile: () => null },
      { kind: 'file', webkitGetAsEntry: () => ({ isDirectory: false }), getAsFile: () => loose },
    ];
    items.length = 2;
    const transfer = { types: ['Files'], items: Object.assign(items, { length: 2 }), dropEffect: 'none' };
    const event = new Event('drop', { bubbles: true, cancelable: true });
    Object.defineProperty(event, 'dataTransfer', { value: transfer });
    window.dispatchEvent(event);
  });
  await expect(ana.page.locator('.folder-chip')).toContainText('Dropped');
  await expect(ana.page.locator('.folder-chip')).toContainText('2 files');
  await expect(ana.page.locator('.attachment-chip:not(.folder-chip)')).toContainText('loose.txt');
  await ana.page.locator('footer.input-bar .send-btn').click();

  await expect(bo.page.locator('.file-card')).toHaveCount(2, { timeout: 10000 });
  await bo.page.locator('.folder-card .folder-browse-btn').click();
  await expect.poll(() => entryNames(bo.page)).toEqual(['inner', 'one.txt']);
  await entry(bo.page, 'inner').click();
  expect((await downloadVia(bo.page, entry(bo.page, 'two.txt'))).text).toBe('22');
});

test('a folder stays browsable after the link is rotated, and goes with its sharer', async ({ browser }) => {
  const { members: [ana, bo] } = await room(browser, ['Ana', 'Bo']);
  await bo.page.evaluate(() => window.__chalkroom.awayGraceMs(3000));
  await shareFolder(bo.page, makeFolder('Docs', { 'a.txt': 'kept across the move' }));
  await expect(ana.page.locator('.folder-card')).toContainText('Docs', { timeout: 10000 });

  ana.page.on('dialog', (dialog) => dialog.accept());
  await ana.page.locator('#rotate-link-btn').click();
  await expect(ana.page.locator('.system-notice', { hasText: 'new link' })).toBeVisible({ timeout: 20000 });
  for (const m of [ana, bo]) await expectDirectMesh(m.page, ['Ana', 'Bo'], m === ana ? 'Ana' : 'Bo');

  await ana.page.evaluate(() => window.__chalkroom.awayGraceMs(3000));
  await ana.page.locator('.folder-card .folder-browse-btn').click();
  await expect.poll(() => entryNames(ana.page)).toEqual(['a.txt']);
  expect((await downloadVia(ana.page, entry(ana.page, 'a.txt'))).text).toBe('kept across the move');

  // Its sharer gone: the browser closes and the card can't be opened.
  await bo.context.close();
  await expect(ana.page.locator('.folder-browser')).toHaveCount(0, { timeout: 30000 });
  await expect(ana.page.locator('.folder-card .folder-browse-btn')).toHaveCount(0);
  await sendMessage(ana.page, 'still here');
});
