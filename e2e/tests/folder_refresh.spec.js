// A folder shared as a snapshot (Firefox, Safari, a dropped folder) doesn't see later
// changes: its sharer can read it again, on their own or when a member asks.
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { test, expect } from '@playwright/test';
import { createRoom, downloadVia, expectDirectMesh, expectNoStorage, inviteFrom, joinRoom, newMember } from './helpers.js';

test.describe.configure({ timeout: 120000 });

const made = [];
test.afterAll(() => {
  for (const base of made) fs.rmSync(base, { recursive: true, force: true });
});

const entryNames = (page) => page.locator('.folder-browser .folder-entry').evaluateAll((rows) => rows.map((row) => row.dataset.name));
const entry = (page, name) => page.locator(`.folder-browser .folder-entry[data-name="${name}"]`);

test('a snapshot folder is read again by its sharer when a member asks', async ({ browser }) => {
  const ana = await newMember(browser, 'Ana');
  const bo = await newMember(browser, 'Bo');
  // As in browsers without a folder picker: folders come through the file input, as they are.
  await ana.page.addInitScript(() => { window.showDirectoryPicker = undefined; });
  const invite = inviteFrom(await createRoom(ana.page, { name: 'Ana' }));
  await joinRoom(bo.page, invite, 'Bo');
  await expectDirectMesh(ana.page, ['Ana', 'Bo'], 'Ana');
  await expectDirectMesh(bo.page, ['Ana', 'Bo'], 'Bo');

  const base = fs.mkdtempSync(path.join(os.tmpdir(), 'chalkroom-refresh-'));
  made.push(base);
  const dir = path.join(base, 'Docs');
  fs.mkdirSync(dir);
  fs.writeFileSync(path.join(dir, 'a.txt'), 'first');

  await ana.page.setInputFiles('#folder-input-hidden', dir);
  await expect(ana.page.locator('.folder-chip')).toHaveAttribute('data-live', 'false');
  await ana.page.locator('footer.input-bar .send-btn').click();
  const anasCard = ana.page.locator('.folder-card');
  const bosCard = bo.page.locator('.folder-card');
  await expect(anasCard.locator('.folder-refresh-btn')).toBeVisible();
  await expect(anasCard.locator('.folder-refresh-asked')).toHaveCount(0);

  await bosCard.locator('.folder-browse-btn').click();
  await expect.poll(() => entryNames(bo.page)).toEqual(['a.txt']);

  // The folder changes on disk; the snapshot doesn't see the new file.
  fs.writeFileSync(path.join(dir, 'b.txt'), 'second');
  await bo.page.locator('.folder-browser .folder-reload').click();
  await expect(bo.page.locator('.folder-browser .folder-loading')).toHaveCount(0);
  expect(await entryNames(bo.page)).toEqual(['a.txt']);
  await bo.page.locator('.folder-browser .folder-close').click();

  // Bo asks; nothing is read until Ana clicks.
  await expect(bosCard.locator('.folder-ask-refresh-btn')).toHaveText('Ask for a refresh');
  await bosCard.locator('.folder-ask-refresh-btn').click();
  await expect(bosCard.locator('.folder-ask-refresh-btn')).toBeDisabled();
  await expect(bosCard.locator('.folder-ask-refresh-btn')).toHaveText('Asked');
  await expect(anasCard.locator('.folder-refresh-asked')).toHaveText('Bo asked you to refresh this folder');
  await bosCard.locator('.folder-browse-btn').click();
  await expect.poll(() => entryNames(bo.page)).toEqual(['a.txt']);
  await bo.page.locator('.folder-browser .folder-close').click();

  // Ana picks the folder again: the same card now serves what it holds now.
  const chooser = ana.page.waitForEvent('filechooser');
  await anasCard.locator('.folder-refresh-btn').click();
  await (await chooser).setFiles(dir);
  await expect(ana.page.locator('.toast')).toHaveText('Folder refreshed: members see what it holds now.');
  await expect(anasCard.locator('.folder-refresh-asked')).toHaveCount(0);
  // Nothing was staged, and there is still one card.
  await expect(ana.page.locator('.folder-chip')).toHaveCount(0);
  await expect(ana.page.locator('.folder-card')).toHaveCount(1);
  await expect(bo.page.locator('.folder-card')).toHaveCount(1);

  await bosCard.locator('.folder-browse-btn').click();
  await expect.poll(() => entryNames(bo.page)).toEqual(['a.txt', 'b.txt']);
  expect((await downloadVia(bo.page, entry(bo.page, 'b.txt'))).text).toBe('second');
  expect((await downloadVia(bo.page, entry(bo.page, 'a.txt'))).text).toBe('first');
  await bo.page.locator('.folder-browser .folder-close').click();

  // The folder button still stages a new folder afterwards.
  await ana.page.setInputFiles('#folder-input-hidden', dir);
  await expect(ana.page.locator('.folder-chip')).toContainText('Docs');
  await expectNoStorage(ana.page);
  await expectNoStorage(bo.page);
});

test('a live folder needs no refresh: neither button is offered', async ({ browser }) => {
  const ana = await newMember(browser, 'Ana');
  const bo = await newMember(browser, 'Bo');
  await ana.page.addInitScript(() => {
    window.showDirectoryPicker = async () => (await navigator.storage.getDirectory()).getDirectoryHandle('Live', { create: true });
  });
  const invite = inviteFrom(await createRoom(ana.page, { name: 'Ana' }));
  await joinRoom(bo.page, invite, 'Bo');
  await expectDirectMesh(ana.page, ['Ana', 'Bo'], 'Ana');
  await ana.page.evaluate(async () => {
    const dir = await (await navigator.storage.getDirectory()).getDirectoryHandle('Live', { create: true });
    const writable = await (await dir.getFileHandle('a.txt', { create: true })).createWritable();
    await writable.write('first');
    await writable.close();
  });
  await ana.page.locator('.folder-btn').click();
  await expect(ana.page.locator('.folder-chip')).toHaveAttribute('data-live', 'true');
  await ana.page.locator('footer.input-bar .send-btn').click();
  await expect(bo.page.locator('.folder-card .folder-browse-btn')).toBeVisible();
  await expect(bo.page.locator('.folder-card .folder-ask-refresh-btn')).toHaveCount(0);
  await expect(ana.page.locator('.folder-card .folder-refresh-btn')).toHaveCount(0);
});
