import { test, expect } from '@playwright/test';
import { expectAudioFrom, expectDirectMesh, expectNoStorage, joinVoice, sentTracks, twoMembers, voiceChip } from './helpers.js';

test.describe.configure({ timeout: 120000 });

const settings = async (page, id, on) => {
  await page.locator('#audio-settings-btn').click();
  await page.locator(id).setChecked(on);
  await page.locator('.modal-content button:has-text("Close")').click();
};

test('join voice muted: nothing is heard until the member unmutes, and a new link keeps the mute', async ({ browser }) => {
  const [ana, bo] = await twoMembers(browser);
  // Off by default.
  await ana.page.locator('#audio-settings-btn').click();
  await expect(ana.page.locator('#join-muted-toggle')).not.toBeChecked();
  await expect(ana.page.locator('#typing-toggle')).toBeChecked();
  await ana.page.locator('.modal-content button:has-text("Close")').click();

  await settings(ana.page, '#join-muted-toggle', true);
  await joinVoice(bo.page);
  await joinVoice(ana.page);
  // In the lounge and shown as muted from the first moment; the sent track is disabled.
  await expect(ana.page.locator('#mic-btn')).toHaveClass(/muted/);
  await expect(voiceChip(bo.page, 'Ana')).toHaveAttribute('data-mic', 'off');
  await expect.poll(async () => (await sentTracks(ana.page, 'audio'))[0]?.enabled).toBe(false);
  // Ana still hears Bo.
  await expectAudioFrom(ana.page, 1);

  // The admin rotates the link: Ana is back in voice, still muted.
  ana.page.once('dialog', (dialog) => dialog.accept());
  await ana.page.locator('#rotate-link-btn').click();
  for (const [m, n] of [[ana, 'Ana'], [bo, 'Bo']]) {
    await expect(m.page.locator('.system-notice', { hasText: 'The admin moved the room to a new link' })).toBeVisible({ timeout: 15000 });
    await expectDirectMesh(m.page, ['Ana', 'Bo'], n);
    await expect(m.page.locator('#leave-voice-btn')).toBeVisible({ timeout: 15000 });
  }
  await expect(ana.page.locator('#mic-btn')).toHaveClass(/muted/);
  await expect(voiceChip(bo.page, 'Ana')).toHaveAttribute('data-mic', 'off', { timeout: 15000 });
  await expect.poll(async () => (await sentTracks(ana.page, 'audio'))[0]?.enabled, { timeout: 15000 }).toBe(false);

  // Unmuting works as ever.
  await ana.page.locator('#mic-btn').click();
  await expect(voiceChip(bo.page, 'Ana')).toHaveAttribute('data-mic', 'on');
  expect((await sentTracks(ana.page, 'audio'))[0].enabled).toBe(true);

  await expectNoStorage(ana.page);
  for (const m of [ana, bo]) await m.context.close();
});

test('with "show others when I\'m typing" off, nobody sees this member typing', async ({ browser }) => {
  const [ana, bo] = await twoMembers(browser);
  await settings(bo.page, '#typing-toggle', false);
  await bo.page.locator('footer.input-bar textarea').pressSequentially('Typing in private', { delay: 30 });
  await ana.page.waitForTimeout(2000);
  await expect(ana.page.locator('.typing-indicator')).toHaveText('');
  // Bo still sees others typing, and the message itself arrives.
  await ana.page.locator('footer.input-bar textarea').pressSequentially('Ana types', { delay: 30 });
  await expect(bo.page.locator('.typing-indicator')).toHaveText('Ana is typing…', { timeout: 10000 });
  await bo.page.locator('footer.input-bar .send-btn').click();
  await expect(ana.page.locator('.message-bubble', { hasText: 'Typing in private' })).toBeVisible();
  // Back on: shown again.
  await settings(bo.page, '#typing-toggle', true);
  await ana.page.locator('footer.input-bar .send-btn').click();
  await bo.page.locator('footer.input-bar textarea').pressSequentially('Now visible', { delay: 30 });
  await expect(ana.page.locator('.typing-indicator')).toHaveText('Bo is typing…', { timeout: 10000 });
  for (const m of [ana, bo]) await m.context.close();
});
