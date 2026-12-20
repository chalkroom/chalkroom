import { defineConfig } from '@playwright/test';

export default defineConfig({
  testDir: './tests',
  timeout: 30000,
  expect: {
    timeout: 10000,
  },
  fullyParallel: false,
  workers: 1,
  use: {
    baseURL: 'http://127.0.0.1:3333',
    headless: true,
    ignoreHTTPSErrors: true,
    launchOptions: {
      args: [
        '--use-fake-ui-for-media-stream',
        '--use-fake-device-for-media-stream',
        '--autoplay-policy=user-gesture-required',
        '--auto-select-desktop-capture-source=Entire screen',
      ],
    },
  },
  webServer: [
    {
      command: 'cd .. && cargo run -p server -- --http --port 3333 --static-dir crates/client/dist-e2e',
      url: 'http://127.0.0.1:3333/health',
      reuseExistingServer: true,
      timeout: 60000,
    },
    {
      // The remote-control companion app. It takes no options; the test code (an environment
      // variable, tests only) makes it record input instead of injecting it.
      command: 'cd .. && CHALKROOM_HOST_TEST_CODE=TEST-0000 CHALKROOM_HOST_PORT=7499 cargo run -p host-agent',
      url: 'http://127.0.0.1:7499/health',
      reuseExistingServer: true,
      timeout: 180000,
    },
    {
      // A second computer's app: the member who uses a forwarded service runs one too.
      command: 'cd .. && CHALKROOM_HOST_TEST_CODE=TEST-0000 CHALKROOM_HOST_PORT=7498 cargo run -p host-agent',
      url: 'http://127.0.0.1:7498/health',
      reuseExistingServer: true,
      timeout: 180000,
    },
  ],
});
