// Local-only chat tools: Markdown in messages, the multi-line message box, search over
// the messages a tab holds, and per-member volume.
import { test, expect } from '@playwright/test';
import { createRoom, joinRoom, inviteFrom, newMember, sendMessage, expectDirectMesh, joinVoice, voiceChip, expectAudioFrom, expectNoStorage } from './helpers.js';

async function pair(browser) {
  const ana = await newMember(browser, 'Ana');
  const bo = await newMember(browser, 'Bo');
  const adminUrl = await createRoom(ana.page, { name: 'Ana' });
  await joinRoom(bo.page, inviteFrom(adminUrl), 'Bo');
  await expectDirectMesh(ana.page, ['Ana', 'Bo'], 'Ana');
  return { ana, bo };
}

test('Markdown is shown as formatting, never as HTML, and plain text stays as typed', async ({ browser }) => {
  const { ana, bo } = await pair(browser);

  await sendMessage(ana.page, 'This is **bold**, *slanted*, ~~gone~~ and `let x = 1;` see https://example.org/page.');
  const first = bo.page.locator('.message-row.peer .message-bubble').first();
  await expect(first.locator('strong')).toHaveText('bold');
  await expect(first.locator('em')).toHaveText('slanted');
  await expect(first.locator('s')).toHaveText('gone');
  await expect(first.locator('code.md-code')).toHaveText('let x = 1;');
  const link = first.locator('a.md-link');
  await expect(link).toHaveText('https://example.org/page');
  await expect(link).toHaveAttribute('href', 'https://example.org/page');
  await expect(link).toHaveAttribute('rel', 'noopener noreferrer');
  await expect(link).toHaveAttribute('target', '_blank');

  // Markup typed into a message is text: nothing of it becomes an element.
  await sendMessage(ana.page, '<img src=x onerror="window.__pwned=1"> <b>not bold</b> [x](javascript:alert(1)) snake_case_name 2 * 3 * 4');
  const second = bo.page.locator('.message-row.peer .message-bubble').nth(1);
  await expect(second).toHaveText('<img src=x onerror="window.__pwned=1"> <b>not bold</b> [x](javascript:alert(1)) snake_case_name 2 * 3 * 4');
  await expect(second.locator('img, b, a, em, strong')).toHaveCount(0);
  expect(await bo.page.evaluate(() => window.__pwned)).toBeUndefined();

  // Shift+Enter adds a line, Enter sends: a code block keeps its lines and markers.
  const box = ana.page.locator('#message-input');
  await box.click();
  for (const line of ['Run this:', '```sh', 'echo **hi**', '  ls -la', '```']) {
    await ana.page.keyboard.type(line);
    await ana.page.keyboard.press('Shift+Enter');
  }
  await ana.page.keyboard.type('- one');
  await ana.page.keyboard.press('Shift+Enter');
  await ana.page.keyboard.type('- two');
  const oneLine = (await box.boundingBox()).height;
  expect(oneLine).toBeGreaterThan(80);
  await ana.page.keyboard.press('Enter');
  await expect(box).toHaveValue('');
  const third = bo.page.locator('.message-row.peer .message-bubble').nth(2);
  await expect(third.locator('pre.md-pre')).toHaveText('echo **hi**\n  ls -la');
  await expect(third.locator('pre.md-pre')).toHaveAttribute('data-lang', 'sh');
  await expect(third.locator('ul.md-list li')).toHaveText(['one', 'two']);
  await expect(third.locator('.md-p')).toHaveText('Run this:');
  // The box is back to one line.
  await expect.poll(async () => (await box.boundingBox()).height).toBeLessThan(60);

  // The author edits the text they typed, not its rendering.
  const own = ana.page.locator('.message-row.self').first();
  await own.hover();
  await own.locator('.edit-btn').click();
  await expect(box).toHaveValue('This is **bold**, *slanted*, ~~gone~~ and `let x = 1;` see https://example.org/page.');
  await ana.page.keyboard.press('Escape');

  // Private messages read the same way.
  await ana.page.locator('.member-row', { hasText: 'Bo' }).locator('.dm-btn').click();
  await ana.page.locator('#dm-panel input').fill('psst **secret**');
  await ana.page.locator('#dm-panel input').press('Enter');
  await bo.page.locator('.member-row', { hasText: 'Ana' }).locator('.dm-btn').click();
  await expect(bo.page.locator('#dm-panel .dm-line.peer .dm-text strong')).toHaveText('secret');
  await expectNoStorage(bo.page);
});

test('search walks through the messages this tab holds', async ({ browser }) => {
  const { ana, bo } = await pair(browser);
  for (const text of ['The budget is ready', 'Lunch at noon?', 'BUDGET review on Friday', 'See you there']) {
    await sendMessage(ana.page, text);
  }
  await sendMessage(bo.page, 'I read the budget');
  await expect(bo.page.locator('.message-row')).toHaveCount(5);

  await expect(bo.page.locator('.search-bar')).toHaveCount(0);
  await bo.page.locator('#search-btn').click();
  const input = bo.page.locator('#search-input');
  await expect(input).toBeFocused();
  await expect(input).toHaveAttribute('autocomplete', 'off');
  await input.fill('budget');
  // The newest match first.
  await expect(bo.page.locator('.search-count')).toHaveText('1 / 3');
  const current = bo.page.locator('.message-row.search-current');
  await expect(current).toHaveCount(1);
  await expect(current.locator('.message-bubble')).toHaveText('I read the budget');
  await input.press('Enter');
  await expect(bo.page.locator('.search-count')).toHaveText('2 / 3');
  await expect(current.locator('.message-bubble')).toHaveText('BUDGET review on Friday');
  await bo.page.locator('#search-prev-btn').click();
  await expect(current.locator('.message-bubble')).toHaveText('The budget is ready');
  await bo.page.locator('#search-prev-btn').click();
  await expect(bo.page.locator('.search-count')).toHaveText('1 / 3');
  await bo.page.locator('#search-next-btn').click();
  await expect(current.locator('.message-bubble')).toHaveText('The budget is ready');

  // A message that arrives while searching is found too.
  await sendMessage(ana.page, 'budget approved');
  await expect(bo.page.locator('.search-count')).toContainText('/ 4');

  await input.fill('no such words');
  await expect(bo.page.locator('.search-count')).toHaveText('No matches');
  await expect(current).toHaveCount(0);

  await input.press('Escape');
  await expect(bo.page.locator('.search-bar')).toHaveCount(0);
  await expect(current).toHaveCount(0);
  // Opened again, the box is empty: the query was not kept.
  await bo.page.locator('#search-btn').click();
  await expect(input).toHaveValue('');
  await expectNoStorage(bo.page);
});

test('a member is turned down for one listener only', async ({ browser }) => {
  const ana = await newMember(browser, 'Ana');
  const bo = await newMember(browser, 'Bo');
  const cy = await newMember(browser, 'Cy');
  const adminUrl = await createRoom(ana.page, { name: 'Ana' });
  await joinRoom(bo.page, inviteFrom(adminUrl), 'Bo');
  await joinRoom(cy.page, inviteFrom(adminUrl), 'Cy');
  await expectDirectMesh(ana.page, ['Ana', 'Bo', 'Cy'], 'Ana');
  for (const member of [ana, bo, cy]) await joinVoice(member.page);
  await expectAudioFrom(ana.page, 2);

  const volumes = (page) => page.evaluate(() => Object.fromEntries(
    [...document.querySelectorAll('audio.remote-audio')].map((a) => [a.id.replace('remote-audio-', ''), a.volume]),
  ));
  const pubkeyOf = (page, name) => voiceChip(page, name).getAttribute('data-pubkey');
  const bosKey = await pubkeyOf(ana.page, 'Bo');
  const cysKey = await pubkeyOf(ana.page, 'Cy');

  // Nothing to adjust on our own chip.
  await expect(voiceChip(ana.page, 'Ana').locator('.voice-volume-btn')).toHaveCount(0);
  const chip = voiceChip(ana.page, 'Bo');
  await expect(chip.locator('.voice-volume')).toHaveCount(0);
  await chip.locator('.voice-volume-btn').click();
  await chip.locator('.voice-volume').fill('30');
  await expect(chip.locator('.voice-volume-level')).toHaveText('30%');
  await expect.poll(() => volumes(ana.page)).toEqual({ [bosKey]: 0.3, [cysKey]: 1 });
  // Bo still sounds as before to Cy, and nobody was told.
  const anasKey = await pubkeyOf(cy.page, 'Ana');
  expect(await volumes(cy.page)).toEqual({ [bosKey]: 1, [anasKey]: 1 });
  await expect(voiceChip(cy.page, 'Bo').locator('.voice-volume-level')).toHaveCount(0);

  // It holds when Bo's audio starts again.
  await bo.page.locator('#leave-voice-btn').click();
  await expect(voiceChip(ana.page, 'Bo')).toHaveCount(0);
  await joinVoice(bo.page);
  await expect(voiceChip(ana.page, 'Bo').locator('.voice-volume-level')).toHaveText('30%');
  await expect.poll(() => volumes(ana.page)).toEqual({ [bosKey]: 0.3, [cysKey]: 1 });

  // Back to full (the slider stayed open): the mark goes, and the button closes the slider.
  await voiceChip(ana.page, 'Bo').locator('.voice-volume').fill('100');
  await expect(voiceChip(ana.page, 'Bo').locator('.voice-volume-level')).toHaveCount(0);
  await expect.poll(() => volumes(ana.page)).toEqual({ [bosKey]: 1, [cysKey]: 1 });
  await voiceChip(ana.page, 'Bo').locator('.voice-volume-btn').click();
  await expect(voiceChip(ana.page, 'Bo').locator('.voice-volume')).toHaveCount(0);
  await expectNoStorage(ana.page);
});
