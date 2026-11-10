// SPDX-License-Identifier: GPL-3.0-or-later
// Offline navigation tests against the actual UI with mocked desktop commands.
// PLAYWRIGHT_MODULE may point to an existing local Playwright installation.
const assert = require('node:assert/strict');
const path = require('node:path');
const fs = require('node:fs');
const { chromium } = require(process.env.PLAYWRIGHT_MODULE || 'playwright');
const ui = path.resolve(__dirname, '..');
const screenshots = process.env.INSTALLER_SCREENSHOTS;
const scenario = (family = 'ferrari', installed = true, active = false, slot = 'a') => ({
  facts: {
    model: family === 'ferrari' ? 'reMarkable Ferrari' : 'reMarkable Chiappa',
    compatible: [family === 'ferrari' ? 'fsl,imx8mm' : 'fsl,imx93'],
    running_slot: slot, os_version: '3.28.0.172', kernel_release: 'stock-kernel',
    quill_library_sha256: 'quill', android_running: active,
    inactive_android_present: installed && !active,
    inactive_android_stock_slot: slot, inactive_android_slot: slot === 'a' ? 'b' : 'a',
    inactive_android_device_family: family, inactive_android_os_version: '3.28.0.172',
    inactive_android_quill_sha256: 'quill', inactive_android_release_id: 'installed-release',
    inactive_android_runtime_channel: `android13-${family}`,
  },
  releases: [{ id: 'installed-release', name: 'Android 13', device: family,
    requires_base_os: '3.28.0.172', requires_kernel_release: 'stock-kernel',
    requires_quill_sha256: 'quill', runtime_channel: `android13-${family}`,
    host_payload: { size_bytes: 1 }, runtime_rootfs: { size_bytes: 1 }, runtime_overlay: { size_bytes: 1 },
  }],
  pending: null, catalogFailure: false, bootFailure: false, stockFailure: false,
  holdStock: false, holdCatalog: false, holdRefresh: false,
});
(async () => {
  const browser = await chromium.launch({
    executablePath: process.env.CHROMIUM_PATH || undefined,
    headless: true, args: ['--disable-background-networking'],
  });
  const errors = [];
  async function setup(fixture, options = {}) {
    const { welcomeOnly = false, ...browserOptions } = options;
    const context = await browser.newContext({ viewport: { width: 1080, height: 820 }, ...browserOptions });
    await context.route('**/*', route => route.request().url().startsWith('file:') ? route.continue() : route.abort());
    await context.addInitScript(fixture => {
      window.fixture = fixture;
      window.calls = [];
      window.listeners = {};
      window.progressSnapshot = null;
      const plan = kind => ({ kind, summary: `${kind} review`, confirmation: `${kind}:test`, steps: [
        { kind: 'rebind' }, ...(kind === 'boot_android' ? [
          { kind: 'verify_installed_android', slot: 'b' }, { kind: 'prepare_stock' },
          { kind: 'rebind' }, { kind: 'boot_android', android_slot: 'b' },
          { kind: 'confirm_android_healthy', android_slot: 'b' },
        ] : []),
      ] });
      window.__TAURI__ = {
        core: { invoke: async (command, args) => {
          window.calls.push({ command, args });
          const f = window.fixture;
          switch (command) {
            case 'installer_build_identity': return 'TEST · tablet actions preview';
            case 'host_power_environment': return null;
            case 'current_progress': return window.progressSnapshot;
            case 'run_plan':
              await new Promise(resolve => { window.finishRun = resolve; });
              return { facts: structuredClone(f.facts), verifiedAndroidSlot: 'b', warning: null };
            case 'connect':
              if (f.holdConnect) await new Promise(resolve => { window.finishConnect = resolve; });
              if (f.connectFailure) throw 'The SSH password was not accepted.';
              return { facts: structuredClone(f.facts) };
            case 'pending_recovery': return f.pending;
            case 'refresh_facts':
              if (f.holdRefresh) await new Promise(resolve => { window.finishRefresh = resolve; });
              return structuredClone(f.facts);
            case 'load_releases':
              if (f.holdCatalog) await new Promise(resolve => { window.finishCatalog = resolve; });
              if (f.catalogFailure) throw 'The release list is unavailable.';
              return { releases: f.releases };
            case 'preflight': return f.preflight || { checks: [], release_id: f.releases[0]?.id };
            case 'build_update_plan': return f.updatePlan;
            case 'build_boot_plan':
              if (f.bootFailure || !f.facts.inactive_android_release_id) throw 'Android failed the boot safety checks.';
              return plan('boot_android');
            case 'pick_backup_dir': return '/test/backup';
            case 'build_install_plan': return plan('install');
            case 'recovery_review_status': return null;
            case 'build_recovery_plan': return plan(args.request.uninstall ? 'uninstall' : 'restore');
            case 'restart_stock_for_recovery':
              if (f.holdStock) await new Promise(resolve => { window.finishStock = resolve; });
              if (f.stockFailure) throw 'Stock could not be verified.';
              f.facts.android_running = false;
              f.facts.inactive_android_present = true;
              return structuredClone(f.facts);
            default: throw new Error(`Unexpected command: ${command}`);
          }
        } }, event: { listen: async (name, callback) => { window.listeners[name] = callback; return () => {}; } },
      };
    }, fixture);
    const page = await context.newPage();
    page.on('pageerror', error => errors.push(error.message));
    await page.goto(`file://${ui}/index.html`);
    assert.equal(await page.locator('#usage-counts').count(), 0);
    assert.equal(await page.locator('.rail input[type="checkbox"]').count(), 0);
    assert.equal(await page.locator('#initial-risk').isChecked(), false);
    assert.equal(await page.locator('#risk-summary').isVisible(), true);
    assert.equal(await page.locator('#usage-summary').isVisible(), true);
    assert.match(await page.locator('.welcome-acceptance').innerText(), /agree to the usage counts/);
    assert.match(await page.locator('#usage-details').textContent(), /only the technical information needed/);
    assert.equal(await page.locator('#connect').isDisabled(), true);
    if (welcomeOnly) return { page, close: () => context.close() };
    await page.fill('#password', 'test-only-password');
    assert.equal(await page.locator('#connect').isDisabled(), true);
    await page.locator('#connect-form').evaluate(form => form.requestSubmit());
    assert.equal(await commandCount(page, 'connect'), 0, 'submission before acceptance must not reach SSH');
    await page.check('#initial-risk');
    assert.equal(await page.locator('#connect').isEnabled(), true);
    await page.uncheck('#initial-risk');
    assert.equal(await page.locator('#connect').isDisabled(), true);
    await page.check('#initial-risk');
    await page.locator('#password').press('Enter');
    await stage(page, 'actions');
    assert.equal(await page.locator('#password').inputValue(), '');
    assert.equal(await page.evaluate(() => calls.find(c => c.command === 'connect').args.initialRiskAcknowledged), true);
    assert.equal(await page.evaluate(() => document.activeElement.id), 'actions-title');
    assert.equal(await page.locator('#stepper [aria-current="step"]').innerText(), 'Tablet actions');
    assert.equal(await commandCount(page, 'load_releases'), 0, 'login must not depend on the release server');
    return { page, close: () => context.close() };
  }
  async function stage(page, name) { await page.locator(`.stage[data-stage="${name}"]:not([hidden])`).waitFor(); }
  async function commandCount(page, command) { return page.evaluate(command => calls.filter(c => c.command === command).length, command); }
  try {
    {
      const f = scenario(); f.holdConnect = true; f.connectFailure = true;
      const h = await setup(f, { welcomeOnly: true });
      await h.page.check('#initial-risk');
      assert.equal(await h.page.locator('#connect').isDisabled(), true, 'password is also required');
      await h.page.fill('#password', 'test-only-password');
      await h.page.locator('#password').press('Enter');
      await h.page.waitForFunction(() => typeof finishConnect === 'function');
      for (const id of ['initial-risk', 'password', 'connect', 'forget-tablet-key']) {
        assert.equal(await h.page.locator(`#${id}`).isDisabled(), true);
      }
      await h.page.locator('#connect-form').evaluate(form => form.requestSubmit());
      assert.equal(await commandCount(h.page, 'connect'), 1, 'pending SSH must not start twice');
      await h.page.evaluate(() => finishConnect());
      await h.page.locator('#connect-error:not([hidden])').waitFor();
      await stage(h.page, 'connect');
      for (const id of ['initial-risk', 'password', 'connect', 'forget-tablet-key']) {
        assert.equal(await h.page.locator(`#${id}`).isEnabled(), true);
      }
      await h.page.evaluate(() => { fixture.holdConnect = false; fixture.connectFailure = false; });
      await h.page.click('#connect'); await stage(h.page, 'actions');
      assert.equal(await commandCount(h.page, 'connect'), 2);
      await h.close();
    }
    for (const [width, height, colorScheme] of [[1080, 820, 'light'], [1080, 820, 'dark'], [900, 640, 'light'], [900, 640, 'dark']]) {
      const h = await setup(scenario(), { welcomeOnly: true, viewport: { width, height }, colorScheme });
      assert.equal(await h.page.evaluate(() => document.querySelector('main').scrollWidth <= document.querySelector('main').clientWidth), true);
      const connect = await h.page.locator('#connect').boundingBox();
      assert.ok(connect.width >= 44 && connect.height >= 44);
      assert.ok(connect.y + connect.height <= height, 'collapsed overview should fit the minimum window');
      const card = await h.page.locator('#connect-form').boundingBox();
      assert.ok(card.y + card.height <= height - 8, 'the connection card should fit without clipping');
      if (screenshots) {
        fs.mkdirSync(screenshots, { recursive: true });
        await h.page.screenshot({ path: path.join(screenshots, `welcome-${width}-${colorScheme}.png`) });
      }
      await h.page.locator('#usage-details summary').focus();
      await h.page.keyboard.press('Enter');
      assert.equal(await h.page.locator('#usage-details').getAttribute('open'), '');
      assert.match(await h.page.locator('#usage-details').innerText(), /IP address/);
      await h.page.keyboard.press('Tab');
      assert.equal(await h.page.evaluate(() => document.activeElement.id), 'password');
      await h.page.keyboard.press('Tab');
      assert.equal(await h.page.evaluate(() => document.activeElement.id), 'initial-risk');
      await h.page.keyboard.press('Space');
      assert.equal(await h.page.locator('#initial-risk').isChecked(), true);
      if (screenshots) {
        await h.page.evaluate(() => { document.querySelector('main').scrollTop = 0; });
        await h.page.screenshot({ path: path.join(screenshots, `welcome-details-${width}-${colorScheme}.png`) });
      }
      await h.close();
    }
    for (const family of ['ferrari', 'chiappa']) {
      for (const slot of ['a', 'b']) {
        const h = await setup(scenario(family, false, false, slot));
        assert.equal(await h.page.locator('#boot-installed').isDisabled(), true);
        assert.equal(await h.page.locator('#action-uninstall').isDisabled(), true);
        assert.equal(await h.page.locator('#action-stock').isDisabled(), true);
        assert.equal(await h.page.locator('#action-install').isEnabled(), true);
        await h.page.click('#action-install'); await stage(h.page, 'checks');
        await h.page.click('#to-choose'); await stage(h.page, 'choose');
        await h.page.click('#pick-backup-dir'); await h.page.click('#to-confirm'); await stage(h.page, 'confirm');
        assert.equal(await h.page.locator('#start').isDisabled(), true);
        assert.equal(await commandCount(h.page, 'run_plan'), 0);
        await h.close();

        const offline = scenario(family, true, false, slot); offline.catalogFailure = true;
        const installed = await setup(offline);
        await installed.page.click('#boot-installed'); await stage(installed.page, 'confirm');
        assert.match(await installed.page.locator('#plan-summary').innerText(), /boot_android/);
        assert.equal(await installed.page.locator('#start').isDisabled(), true);
        assert.equal(await commandCount(installed.page, 'build_install_plan'), 0);
        assert.equal(await commandCount(installed.page, 'load_releases'), 0, 'boot must work without a catalog or package download');
        assert.equal(await commandCount(installed.page, 'preflight'), 0, 'boot must not run installation checks');
        assert.equal(await commandCount(installed.page, 'run_plan'), 0);
        await installed.page.click('#back-to-choose'); await stage(installed.page, 'actions');
        assert.equal(await installed.page.evaluate(() => state.plan), null);
        await installed.page.click('#action-uninstall'); await stage(installed.page, 'recovery');
        assert.equal(await installed.page.locator('#recovery-uninstall').isChecked(), true);
        assert.equal(await installed.page.locator('#recovery-delete-data').isChecked(), false);
        await installed.page.click('#review-recovery'); await stage(installed.page, 'confirm');
        assert.match(await installed.page.locator('#plan-summary').innerText(), /uninstall/);
        assert.equal(await installed.page.locator('#start').isDisabled(), true);
        assert.equal(await commandCount(installed.page, 'run_plan'), 0);
        await installed.close();
      }
    }
    for (const intent of ['action-install']) {
      const f = scenario(); f.catalogFailure = true;
      const h = await setup(f);
      await h.page.click(`#${intent}`); await stage(h.page, 'source');
      await h.page.evaluate(() => { fixture.catalogFailure = false; });
      await h.page.click('#retry-manifest'); await stage(h.page, intent === 'boot-installed' ? 'confirm' : 'checks');
      assert.equal(await commandCount(h.page, 'run_plan'), 0);
      await h.close();
    }
    for (const problem of ['bootFailure', 'missingRelease']) {
      const f = scenario();
      if (problem === 'missingRelease') f.facts.inactive_android_release_id = ''; else f.bootFailure = true;
      const h = await setup(f);
      await h.page.click('#boot-installed');
      await h.page.locator('#actions-error:not([hidden])').waitFor();
      await stage(h.page, 'actions');
      assert.equal(await commandCount(h.page, 'run_plan'), 0);
      await h.close();
    }
    for (const active of [false, true]) {
      const f = scenario('chiappa', true, active); f.pending = { sessionId: 'test', targetSlot: 'b', primaryBackupSet: '/test/backup' };
      const h = await setup(f);
      assert.equal(await h.page.locator('#actions-pending').isVisible(), true);
      for (const id of ['boot-installed', 'action-install', 'action-uninstall']) assert.equal(await h.page.locator(`#${id}`).isDisabled(), true);
      await h.page.click('#actions-recovery'); await stage(h.page, 'recovery');
      assert.equal(await h.page.locator('#pending-recovery').isVisible(), true);
      assert.equal(await h.page.locator('#recovery-uninstall').isChecked(), false);
      await h.close();
    }
    for (const [width, height, colorScheme, reducedMotion] of [[1080, 820, 'light', 'no-preference'], [900, 640, 'dark', 'reduce']]) {
      const h = await setup(scenario(), { viewport: { width, height }, colorScheme, reducedMotion });
      await h.page.click('#boot-installed'); await stage(h.page, 'confirm');
      assert.equal(await h.page.locator('#stepper [data-stage="checks"]').isVisible(), false);
      assert.equal(await h.page.locator('#stepper [data-stage="choose"]').isVisible(), false);
      assert.equal(await h.page.locator('#stepper [data-stage="run"]').innerText(), 'Boot Android');
      assert.match(await h.page.locator('#write-notice').innerText(), /not rewritten/);
      assert.equal(await h.page.locator('#start').innerText(), 'Boot Android');
      assert.deepEqual(await h.page.locator('#plan .what').allTextContents(),
        ['Verify installed Android', 'Prepare a safe restart', 'Start Android']);
      await h.page.fill('#confirmation', 'boot_android:test');
      await h.page.check('#write-risk'); await h.page.click('#start');
      await h.page.waitForFunction(() => typeof finishRun === 'function');
      assert.equal(await h.page.evaluate(() => 'shareUsageCounts' in calls.find(c => c.command === 'run_plan').args), false);
      await h.page.evaluate(() => {
        window.progressSnapshot = {
          runId: calls.find(c => c.command === 'run_plan').args.runId,
          sequence: 1, index: 2, total: 6, completedSteps: 2, state: 'running',
          title: 'Prepare stock update safety', fraction: null, overallFraction: 2 / 6,
          detail: 'Waiting for stock updater services to stop',
        };
        listeners['installer://step']({ payload: progressSnapshot });
      });
      assert.equal(await h.page.locator('#progress li').count(), 3);
      assert.equal(await h.page.locator('#progress li').nth(0).getAttribute('class'), 'done');
      assert.equal(await h.page.locator('#progress li').nth(1).getAttribute('class'), 'running');
      assert.equal(await h.page.locator('#current-bar').getAttribute('value'), null);
      assert.equal(await h.page.locator('#current-bar').evaluate(el => getComputedStyle(el).animationName), reducedMotion === 'reduce' ? 'none' : 'progress-activity');
      await h.page.evaluate(() => {
        progressSnapshot = { ...progressSnapshot, sequence: 2, detail: 'Waiting for stock updater services to stop · waiting 12s' };
        listeners['installer://step']({ payload: progressSnapshot });
      });
      assert.match(await h.page.locator('#run-detail').innerText(), /waiting 12s/);
      assert.equal(await h.page.locator('#overall-percent').innerText(), '33%');
      assert.equal(await h.page.locator('#progress li.done').count(), 1);
      if (screenshots) {
        fs.mkdirSync(screenshots, { recursive: true });
        await h.page.evaluate(() => {
          runStartedAt = performance.now() - 42000;
          stageStartedAt = performance.now() - 12000;
          updateRunMonitor();
          document.querySelector('main').scrollTop = 0;
        });
        await h.page.screenshot({ path: path.join(screenshots, `boot-progress-${width}-${colorScheme}.png`) });
      }
      await h.page.evaluate(() => {
        progressSnapshot = { ...progressSnapshot, sequence: 3, index: 5, completedSteps: 5,
          overallFraction: 5 / 6, detail: 'Waiting for Android to become ready' };
        listeners['installer://step']({ payload: progressSnapshot });
      });
      assert.equal(await h.page.locator('#progress li.done').count(), 2);
      assert.equal(await h.page.locator('#run-current').innerText(), 'Start Android');
      await h.page.evaluate(() => finishRun()); await stage(h.page, 'done');
      assert.equal(await commandCount(h.page, 'load_releases'), 0);
      await h.close();
    }
    for (const fail of [false, true]) {
      const f = scenario('ferrari', true, true); f.holdStock = true; f.stockFailure = fail;
      const h = await setup(f);
      assert.equal(await h.page.locator('#boot-installed').isDisabled(), true);
      await h.page.click('#action-stock'); await stage(h.page, 'stock');
      assert.equal(await commandCount(h.page, 'restart_stock_for_recovery'), 0);
      assert.equal(await h.page.locator('#stock-start').isDisabled(), true);
      await h.page.check('#stock-ack'); await h.page.click('#stock-start');
      assert.equal(await h.page.evaluate(() => calls.find(c => c.command === 'restart_stock_for_recovery').args), undefined);
      for (const id of ['stock-start', 'stock-back', 'stock-ack']) assert.equal(await h.page.locator(`#${id}`).isDisabled(), true);
      await h.page.evaluate(() => finishStock());
      if (fail) {
        await h.page.locator('#stock-error:not([hidden])').waitFor();
        await stage(h.page, 'stock');
        assert.equal(await h.page.locator('#stock-start').isDisabled(), true);
      } else {
        await stage(h.page, 'actions');
        assert.match(await h.page.locator('#actions-status').innerText(), /stock slot is ready/);
        assert.equal(await h.page.locator('#boot-installed').isEnabled(), true);
      }
      assert.equal(await commandCount(h.page, 'load_releases'), 0);
      await h.close();
    }
    const running = await setup(scenario('chiappa', true, true));
    await running.page.click('#action-install'); await stage(running.page, 'stock');
    await running.page.check('#stock-ack'); await running.page.click('#stock-start'); await stage(running.page, 'checks');
    assert.equal(await commandCount(running.page, 'build_install_plan'), 0);
    await running.close();

    const stale = scenario(); stale.holdRefresh = true;
    const locked = await setup(stale);
    await locked.page.click('#actions-refresh');
    assert.equal(await locked.page.locator('#action-install').isDisabled(), true);
    await locked.page.evaluate(() => { fixture.facts.inactive_android_present = false; finishRefresh(); });
    await locked.page.waitForFunction(() => !state.actionBusy);
    assert.equal(await locked.page.locator('#boot-installed').isDisabled(), true);
    await locked.close();

    for (const [width, height, colorScheme] of [[1080, 820, 'light'], [900, 640, 'light'], [900, 640, 'dark']]) {
      const h = await setup(scenario('chiappa'), { viewport: { width, height }, colorScheme, reducedMotion: 'reduce' });
      for (const id of ['action-stock', 'boot-installed', 'action-install', 'action-uninstall']) {
        const box = await h.page.locator(`#${id}`).boundingBox();
        assert.ok(box.width >= 44 && box.height >= 44);
        assert.ok(box.x >= 0 && box.x + box.width <= width);
      }
      await h.page.keyboard.press('Tab');
      assert.equal(await h.page.evaluate(() => document.activeElement.id), 'boot-installed');
      await h.page.keyboard.press('Enter'); await stage(h.page, 'confirm');
      await h.page.click('#back-to-choose'); await stage(h.page, 'actions');
      assert.equal(await h.page.evaluate(() => document.querySelector('main').scrollWidth <= document.querySelector('main').clientWidth), true);
      if (screenshots) {
        fs.mkdirSync(screenshots, { recursive: true });
        await h.page.screenshot({ path: path.join(screenshots, `tablet-actions-${width}-${colorScheme}.png`) });
      }
      await h.close();
    }

    for (const family of ['ferrari', 'chiappa']) {
      const f = scenario(family, false);
      f.facts.os_version = '3.27.3.0';
      f.preflight = { checks: [{ id: 'base_version', title: 'Stock OS mismatch',
        status: 'blocked', detail: 'An exact stock base is required.',
        remedy: { kind: 'update_stock', device_os: '3.27.3.0', needed_os: '3.28.0.172' },
      }], release_id: null };
      f.updatePlan = { kind: 'update_stock', summary: 'Re-enable stock updates only.',
        confirmation: 'update:test', steps: [{ kind: 'rebind' }, { kind: 'unmask_updater' }],
        stock_update: { required_os: '3.28.0.172', instructions: [
          'On the tablet, open Settings > General > Software and check for updates.',
          'Install only if the offered version is exactly 3.28.0.172. If another version or no update is offered, stop and wait for a compatible Android release. This installer cannot select, reinstall or downgrade stock firmware.',
          'If the exact version is offered, keep the tablet plugged in while installing it. The stock updater replaces Android in the inactive slot if it is installed there.',
          'After the update, restart and unlock the tablet. Reconnect with this installer to check that stock 3.28.0.172, its kernel and display driver match before installing Android again.',
        ] },
      };
      const h = await setup(f, { viewport: { width: family === 'chiappa' ? 760 : 1080, height: 820 } });
      await h.page.click('#action-install'); await stage(h.page, 'checks');
      assert.equal(await h.page.locator('#to-choose').isVisible(), false);
      await h.page.click('#go-update'); await stage(h.page, 'update');
      assert.deepEqual(await h.page.locator('#update-stock-guide li').allTextContents(), f.updatePlan.stock_update.instructions);
      await h.page.click('#update-start'); await stage(h.page, 'confirm');
      assert.deepEqual(await h.page.locator('#confirm-stock-guide li').allTextContents(), f.updatePlan.stock_update.instructions);
      assert.equal(await h.page.locator('#plan li').count(), 2);
      await h.page.fill('#confirmation', 'update:test');
      await h.page.check('#write-risk'); await h.page.click('#start'); await stage(h.page, 'run');
      assert.equal(await h.page.locator('#progress li').count(), 2, 'manual steps are never completed by progress');
      await h.page.waitForFunction(() => typeof window.finishRun === 'function');
      await h.page.evaluate(() => finishRun()); await stage(h.page, 'done');
      assert.match(await h.page.locator('#done-body').innerText(), /No firmware update has been installed/);
      assert.deepEqual(await h.page.locator('#done-stock-guide li').allTextContents(), f.updatePlan.stock_update.instructions);
      assert.equal(await h.page.locator('#restart-app').innerText(), 'Reconnect and check version');
      await h.page.locator('#done-stock-guide li').last().scrollIntoViewIfNeeded();
      assert.equal(await h.page.locator('#done-stock-guide li').last().isVisible(), true);
      assert(await h.page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
      if (screenshots) await h.page.screenshot({ path: path.join(screenshots, 'stock-update-' + family + '.png'), fullPage: true });
      await h.close();
    }
    for (const newer of [true, false]) {
      const f = scenario('ferrari', false);
      f.facts.os_version = newer ? '3.29.0.0' : 'development';
      f.preflight = { checks: [{ id: 'base_version', title: 'No compatible stock upgrade',
        status: 'blocked', detail: 'Published Android requires 3.28.0.172.',
        remedy: { kind: 'impossible', reason: 'This installer cannot downgrade or reinstall stock.' },
      }], release_id: null };
      const h = await setup(f);
      await h.page.click('#action-install'); await stage(h.page, 'checks');
      assert.equal(await h.page.locator('#go-update').isVisible(), false);
      assert.equal(await h.page.locator('#to-choose').isVisible(), false);
      assert.match(await h.page.locator('#checks').innerText(), /cannot downgrade or reinstall/);
      assert.equal(await commandCount(h.page, 'build_update_plan'), 0);
      await h.close();
    }
    assert.deepEqual(errors, []);
    console.log('Welcome and tablet actions browser checks passed: combined acceptance, no sharing switch, connection retry/duplicate protection, both models/slots, fresh/install/boot/uninstall/recovery, catalog retry, stock confirmation, failure, keyboard, layout and themes.');
  } finally { await browser.close(); }
})().catch(error => { console.error(error); process.exitCode = 1; });
