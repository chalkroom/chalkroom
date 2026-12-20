// Replies, pins, polls and raised hands (protocol 18): each is a signed room message, kept in
// the chat log (hands aside), so late joiners see the same thing.
import { test, expect } from '@playwright/test';
import { createRoom, joinRoom, inviteFrom, newMember, sendMessage, expectDirectMesh, joinVoice, voiceChip, expectNoStorage } from './helpers.js';

async function pair(browser) {
  const ana = await newMember(browser, 'Ana');
  const bo = await newMember(browser, 'Bo');
  const invite = inviteFrom(await createRoom(ana.page, { name: 'Ana' }));
  await joinRoom(bo.page, invite, 'Bo');
  await expectDirectMesh(ana.page, ['Ana', 'Bo'], 'Ana');
  await expectDirectMesh(bo.page, ['Ana', 'Bo'], 'Bo');
  return { ana, bo, invite };
}

async function lateJoiner(browser, invite) {
  const cy = await newMember(browser, 'Cy');
  await joinRoom(cy.page, invite, 'Cy');
  await expectDirectMesh(cy.page, ['Ana', 'Bo', 'Cy'], 'Cy');
  return cy;
}

/** The row whose own bubble reads exactly `text` (a reply quoting it doesn't count). */
const rowOf = (page, text) => page.locator('.message-row').filter({ has: page.locator('.message-bubble', { hasText: new RegExp(`^${text.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}$`) }) });

async function act(page, text, button) {
  const row = rowOf(page, text);
  await row.hover();
  await row.locator(button).click();
}

test('a reply quotes the message it answers, follows its edits and jumps to it', async ({ browser }) => {
  const { ana, bo, invite } = await pair(browser);
  await sendMessage(ana.page, 'Where shall we meet?');
  await sendMessage(ana.page, 'Bring snacks');
  await expect(rowOf(bo.page, 'Bring snacks')).toHaveCount(1);

  // Esc drops the reply before anything is sent.
  await act(bo.page, 'Bring snacks', '.reply-btn');
  await expect(bo.page.locator('.reply-bar')).toContainText('Bring snacks');
  await expect(bo.page.locator('#message-input')).toBeFocused();
  await bo.page.locator('#message-input').press('Escape');
  await expect(bo.page.locator('.reply-bar')).toHaveCount(0);

  await act(bo.page, 'Where shall we meet?', '.reply-btn');
  await expect(bo.page.locator('.reply-bar .reply-quote-author')).toHaveText('Ana');
  await expect(bo.page.locator('.reply-bar .reply-quote-text')).toHaveText('Where shall we meet?');
  await bo.page.locator('#message-input').fill('At the park');
  await bo.page.locator('#message-input').press('Enter');
  await expect(bo.page.locator('.reply-bar')).toHaveCount(0);

  for (const page of [ana.page, bo.page]) {
    const reply = rowOf(page, 'At the park');
    await expect(reply.locator('.reply-quote-author')).toHaveText('Ana');
    await expect(reply.locator('.reply-quote-text')).toHaveText('Where shall we meet?');
  }
  // A message sent after a reply is a plain one again.
  await sendMessage(bo.page, 'See you');
  await expect(rowOf(ana.page, 'See you').locator('.reply-quote')).toHaveCount(0);

  // The quote is read live: an edit of the original shows in it.
  await act(ana.page, 'Where shall we meet?', '.edit-btn');
  await ana.page.locator('#message-input').fill('Where shall we meet tomorrow?');
  await ana.page.locator('#message-input').press('Enter');
  await expect(rowOf(bo.page, 'At the park').locator('.reply-quote-text')).toHaveText('Where shall we meet tomorrow?');

  // Clicking the quote goes to the original.
  await rowOf(bo.page, 'At the park').locator('.reply-quote').click();
  await expect(rowOf(bo.page, 'Where shall we meet tomorrow?')).toHaveClass(/jump-flash/);
  await expect(rowOf(bo.page, 'Where shall we meet tomorrow?')).not.toHaveClass(/jump-flash/, { timeout: 5000 });

  // A late joiner gets the reply with its quote from history.
  const cy = await lateJoiner(browser, invite);
  await expect(rowOf(cy.page, 'At the park').locator('.reply-quote-text')).toHaveText('Where shall we meet tomorrow?');

  // The original deleted: the reply stays and says so.
  ana.page.once('dialog', (dialog) => dialog.accept());
  await act(ana.page, 'Where shall we meet tomorrow?', '.delete-btn');
  for (const page of [ana.page, bo.page, cy.page]) {
    await expect(rowOf(page, 'At the park').locator('.reply-quote-gone')).toHaveText('Original message not available');
  }
  await expectNoStorage(bo.page);
});

test('any member pins and unpins; the pins bar lists what is pinned, for late joiners too', async ({ browser }) => {
  const { ana, bo, invite } = await pair(browser);
  await sendMessage(ana.page, 'Rules: be kind');
  await sendMessage(ana.page, 'Meeting at 10');
  await expect(rowOf(bo.page, 'Meeting at 10')).toHaveCount(1);
  await expect(ana.page.locator('.pins-bar')).toHaveCount(0);

  await act(bo.page, 'Rules: be kind', '.pin-btn');
  for (const page of [ana.page, bo.page]) {
    await expect(page.locator('#pins-toggle')).toHaveText('📌 1');
    await expect(rowOf(page, 'Rules: be kind')).toHaveAttribute('data-pinned', 'true');
    await expect(rowOf(page, 'Rules: be kind').locator('.pinned-mark')).toBeVisible();
    await expect(rowOf(page, 'Meeting at 10')).toHaveAttribute('data-pinned', 'false');
  }
  await act(ana.page, 'Meeting at 10', '.pin-btn');
  await expect(bo.page.locator('#pins-toggle')).toHaveText('📌 2');
  // Closed, the bar shows the latest message pinned; open, all of them.
  await expect(bo.page.locator('.pin-item')).toHaveCount(1);
  await expect(bo.page.locator('.pin-item .pin-text')).toHaveText('Meeting at 10');
  await bo.page.locator('#pins-toggle').click();
  await expect(bo.page.locator('.pin-item .pin-text')).toHaveText(['Rules: be kind', 'Meeting at 10']);
  await expect(bo.page.locator('.pin-item .pin-author').first()).toHaveText('Ana');
  await bo.page.locator('.pin-item .pin-jump').first().click();
  await expect(rowOf(bo.page, 'Rules: be kind')).toHaveClass(/jump-flash/);

  const cy = await lateJoiner(browser, invite);
  await expect(cy.page.locator('#pins-toggle')).toHaveText('📌 2');

  // Anyone unpins, whoever pinned it.
  await ana.page.locator('#pins-toggle').click();
  await ana.page.locator('.pin-item', { hasText: 'Rules: be kind' }).locator('.pin-remove').click();
  for (const page of [ana.page, bo.page, cy.page]) {
    await expect(page.locator('#pins-toggle')).toHaveText('📌 1');
    await expect(rowOf(page, 'Rules: be kind')).toHaveAttribute('data-pinned', 'false');
  }
  await act(cy.page, 'Meeting at 10', '.pin-btn');
  for (const page of [ana.page, bo.page, cy.page]) await expect(page.locator('.pins-bar')).toHaveCount(0);

  // A pinned message that is deleted leaves the bar.
  await act(bo.page, 'Rules: be kind', '.pin-btn');
  await expect(ana.page.locator('#pins-toggle')).toHaveText('📌 1');
  ana.page.once('dialog', (dialog) => dialog.accept());
  await act(ana.page, 'Rules: be kind', '.delete-btn');
  for (const page of [ana.page, bo.page, cy.page]) await expect(page.locator('.pins-bar')).toHaveCount(0);
  await expectNoStorage(cy.page);
});

test("a poll counts each member's latest vote", async ({ browser }) => {
  const { ana, bo, invite } = await pair(browser);

  await ana.page.locator('#poll-btn').click();
  const create = ana.page.locator('#poll-create-btn');
  await expect(create).toBeDisabled();
  await expect(ana.page.locator('#poll-question')).toHaveAttribute('autocomplete', 'off');
  await ana.page.locator('#poll-question').fill('Lunch?');
  const option = (n) => ana.page.locator('.poll-option-input').nth(n);
  await option(0).fill('Pizza');
  await expect(create).toBeDisabled();
  // The same option twice is one option: still not a poll.
  await option(1).fill('Pizza');
  await expect(create).toBeDisabled();
  await option(1).fill('Soup');
  await expect(create).toBeEnabled();
  await ana.page.locator('#poll-add-option').click();
  await option(2).fill('Salad');
  await create.click();
  await expect(ana.page.locator('.poll-modal')).toHaveCount(0);

  const card = (page) => page.locator('.poll-card');
  const counts = (page) => card(page).locator('.poll-count').allTextContents();
  for (const page of [ana.page, bo.page]) {
    await expect(card(page).locator('.poll-question')).toContainText('Lunch?');
    await expect(card(page).locator('.poll-option-text')).toHaveText(['Pizza', 'Soup', 'Salad']);
    await expect(card(page).locator('.poll-total')).toHaveText('Votes: 0');
  }

  await card(bo.page).locator('.poll-option').nth(0).click();
  for (const page of [ana.page, bo.page]) await expect.poll(() => counts(page)).toEqual(['1', '0', '0']);
  await expect(card(bo.page).locator('.poll-option').nth(0)).toHaveClass(/mine/);
  await expect(card(ana.page).locator('.poll-option').nth(0)).not.toHaveClass(/mine/);

  // A new choice replaces the earlier one.
  await card(ana.page).locator('.poll-option').nth(1).click();
  await card(bo.page).locator('.poll-option').nth(1).click();
  for (const page of [ana.page, bo.page]) {
    await expect.poll(() => counts(page)).toEqual(['0', '2', '0']);
    await expect(card(page).locator('.poll-total')).toHaveText('Votes: 2');
  }
  // Clicking one's own choice takes the vote back.
  await card(bo.page).locator('.poll-option').nth(1).click();
  for (const page of [ana.page, bo.page]) await expect.poll(() => counts(page)).toEqual(['0', '1', '0']);
  await expect(card(bo.page).locator('.poll-option.mine')).toHaveCount(0);

  // A late joiner gets the poll and its tally, and votes too.
  const cy = await lateJoiner(browser, invite);
  await expect.poll(() => counts(cy.page)).toEqual(['0', '1', '0']);
  await card(cy.page).locator('.poll-option').nth(2).click();
  for (const page of [ana.page, bo.page, cy.page]) await expect.poll(() => counts(page)).toEqual(['0', '1', '1']);

  // A poll is found by search, can't be edited, and only its author removes it.
  await bo.page.locator('#search-btn').click();
  await bo.page.locator('#search-input').fill('lunch');
  await expect(bo.page.locator('.search-count')).toHaveText('1 / 1');
  const row = (page) => page.locator('.message-row', { has: page.locator('.poll-card') });
  await row(ana.page).hover();
  await expect(row(ana.page).locator('.edit-btn')).toHaveCount(0);
  await expect(row(bo.page).locator('.delete-btn')).toHaveCount(0);
  ana.page.once('dialog', (dialog) => dialog.accept());
  await row(ana.page).locator('.delete-btn').click();
  for (const page of [ana.page, bo.page, cy.page]) await expect(card(page)).toHaveCount(0);
  await expectNoStorage(ana.page);
});

test('a raised hand shows on the chip for everyone and goes with the voice seat', async ({ browser }) => {
  const { ana, bo } = await pair(browser);
  await expect(ana.page.locator('#hand-btn')).toHaveCount(0);
  await joinVoice(ana.page);
  await joinVoice(bo.page);
  await expect(voiceChip(ana.page, 'Bo')).toHaveAttribute('data-hand', 'false');

  await bo.page.locator('#hand-btn').click();
  await expect(bo.page.locator('#hand-btn')).toHaveClass(/active/);
  for (const page of [ana.page, bo.page]) {
    await expect(voiceChip(page, 'Bo')).toHaveAttribute('data-hand', 'true');
    await expect(voiceChip(page, 'Bo').locator('.voice-chip-hand')).toBeVisible();
    await expect(voiceChip(page, 'Ana')).toHaveAttribute('data-hand', 'false');
  }
  await bo.page.locator('#hand-btn').click();
  await expect(voiceChip(ana.page, 'Bo')).toHaveAttribute('data-hand', 'false');
  await expect(bo.page.locator('#hand-btn')).not.toHaveClass(/active/);

  // Leaving voice lowers it.
  await bo.page.locator('#hand-btn').click();
  await expect(voiceChip(ana.page, 'Bo')).toHaveAttribute('data-hand', 'true');
  await bo.page.locator('#leave-voice-btn').click();
  await expect(voiceChip(ana.page, 'Bo')).toHaveCount(0);
  await joinVoice(bo.page);
  await expect(voiceChip(ana.page, 'Bo')).toHaveAttribute('data-hand', 'false');
  await expect(bo.page.locator('#hand-btn')).not.toHaveClass(/active/);
});
