import { test, expect } from '@playwright/test';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { expectNoStorage, joinVoice, twoMembers } from './helpers.js';

// The speech model takes a while on one thread in a headless browser.
test.describe.configure({ timeout: 240000 });

// Every microphone in these tests speaks a real sentence, over and over ("…ask not what your
// country can do for you, ask what you can do for your country").
const speech = path.join(path.dirname(fileURLToPath(import.meta.url)), '../../crates/captions/tests/data/speech.wav');
test.use({
  launchOptions: {
    args: [
      '--use-fake-ui-for-media-stream',
      '--use-fake-device-for-media-stream',
      `--use-file-for-fake-audio-capture=${speech}`,
      '--autoplay-policy=no-user-gesture-required',
    ],
  },
});

const record = (page) => page.locator('footer.input-bar .record-btn');

/** Every request the page makes, to check where captions get their model. */
function watchRequests(page) {
  const urls = [];
  page.on('request', (request) => urls.push(request.url()));
  return urls;
}

test('live captions: what a member says is written out in the listener\'s tab only', async ({ browser }) => {
  const [ana, bo] = await twoMembers(browser);
  const requests = watchRequests(bo.page);
  const anaRequests = watchRequests(ana.page);
  await joinVoice(ana.page);
  await joinVoice(bo.page);

  // 💬 without a model opens the dialog; this site offers the model.
  await bo.page.locator('#captions-btn').click();
  await expect(bo.page.locator('.captions-modal')).toBeVisible();
  await expect(bo.page.locator('.captions-status')).toHaveAttribute('data-state', 'none');
  expect(requests.filter((u) => u.includes('whisper-tiny.gguf') || u.includes('captions-worker'))).toHaveLength(1); // the HEAD
  await bo.page.locator('#captions-language').selectOption('en');
  await bo.page.locator('#captions-host-btn').click();
  await expect(bo.page.locator('.captions-status')).toHaveAttribute('data-state', 'ready', { timeout: 60000 });
  // Asked for before the model was there: live captions start by themselves.
  await expect(bo.page.locator('#captions-btn')).toHaveClass(/active/);
  await bo.page.locator('#captions-close-btn').click();

  // Ana's microphone speaks; Bo reads it, under Ana's name.
  const bar = bo.page.locator('.captions-bar');
  await expect(bar).toBeVisible();
  await expect(bar.locator('.caption-line').first()).toBeVisible({ timeout: 90000 });
  await expect(bar).toContainText(/country/i, { timeout: 90000 });
  await expect(bar.locator('.caption-name').first()).toHaveText('Ana');

  // Ana sees nothing of it and loaded nothing; the model came from this site and nowhere else.
  await expect(ana.page.locator('.captions-bar')).toHaveCount(0);
  expect(anaRequests.filter((u) => u.includes('gguf') || u.includes('captions-worker'))).toHaveLength(0);
  const origin = new URL(bo.page.url()).origin;
  expect(requests.filter((u) => !u.startsWith(origin) && !u.startsWith('blob:') && !u.startsWith('data:'))).toEqual([]);
  // No request carried anything of the room.
  const room = new URL(bo.page.url()).hash;
  expect(room.length).toBeGreaterThan(10);
  for (const url of requests) expect(url).not.toContain(room.slice(1, 40));

  // Off: the lines go, and nothing more is written.
  await bo.page.locator('#captions-btn').click();
  await expect(bo.page.locator('.captions-bar')).toHaveCount(0);
  await expect(bo.page.locator('#captions-btn')).not.toHaveClass(/active/);
  await expectNoStorage(bo.page);

  // A reload forgets the model, like everything else.
  await bo.page.reload();
  await expect(bo.page.locator('.captions-bar')).toHaveCount(0);

  for (const m of [ana, bo]) await m.context.close();
});

test('a voice message is written out on request, from the copy in this tab', async ({ browser }) => {
  const [ana, bo] = await twoMembers(browser);

  // Ana records about six seconds of the sentence and sends it.
  await record(ana.page).click();
  await expect(record(ana.page)).toHaveText('⏹', { timeout: 10000 });
  await ana.page.waitForTimeout(6500);
  await record(ana.page).click();
  await expect(ana.page.locator('.recorder-review')).toBeVisible({ timeout: 10000 });
  await ana.page.locator('.recorder-review .rec-send').click();

  const card = bo.page.locator('.media-card[data-media-kind="voice"]');
  await expect(card.locator('.voice-play')).toBeEnabled({ timeout: 20000 });

  // 📝 without a model asks for it first.
  await card.locator('.voice-transcribe-btn').click();
  await expect(bo.page.locator('.captions-modal')).toBeVisible();
  await expect(card.locator('.voice-transcript')).toHaveCount(0);

  // A file that is not a speech model is refused.
  await bo.page.setInputFiles('#captions-file-input', { name: 'fake.gguf', mimeType: 'application/octet-stream', buffer: Buffer.alloc(2_000_000, 1) });
  await expect(bo.page.locator('.captions-status')).toHaveAttribute('data-state', 'failed', { timeout: 10000 });

  // The model picked from disk works without asking the site for it.
  const requests = watchRequests(bo.page);
  const model = path.join(path.dirname(fileURLToPath(import.meta.url)), '../../crates/client/models/whisper-tiny.gguf');
  await bo.page.setInputFiles('#captions-file-input', model);
  await expect(bo.page.locator('.captions-status')).toHaveAttribute('data-state', 'ready', { timeout: 60000 });
  expect(requests.filter((u) => u.includes('.gguf'))).toHaveLength(0);
  await bo.page.locator('#captions-close-btn').click();
  // Loading the model alone doesn't turn live captions on.
  await expect(bo.page.locator('.captions-bar')).toHaveCount(0);

  await card.locator('.voice-transcribe-btn').click();
  const transcript = card.locator('.voice-transcript');
  await expect(transcript).toBeVisible();
  await expect(transcript).toHaveAttribute('data-state', 'done', { timeout: 120000 });
  await expect(transcript).toContainText(/\b(country|americans|ask)\b/i);
  // Only in Bo's tab.
  await expect(ana.page.locator('.voice-transcript')).toHaveCount(0);

  await expectNoStorage(bo.page);

  for (const m of [ana, bo]) await m.context.close();
});
