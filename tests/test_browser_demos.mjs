import { test, expect } from '@playwright/test';
test.describe('New demo presets', () => {
  for (const [preset, needle] of [['rtc_clock', '12:00:01'], ['servo', 'deg=10'], ['dac_sine', 'adc='], ['i2c_scan', 'found=2'], ['can_chat', 'rx id=100'], ['stopwatch', 'Stopwatch demo'], ['pwm_wave', 'duty=143 ccr=143'], ['mini_rtos', 'B1 t='], ['sd_logger', 'logger done'], ['board_pill', 'board demo: Blue Pill'], ['board_maple', 'board demo: Maple Mini'], ['board_nucleo', 'board demo: Nucleo-F103RB'], ['board_rc', 'board demo: Generic F103RC'], ['board_pill_echo', 'board echo: Blue Pill'], ['board_maple_echo', 'board echo: Maple Mini'], ['board_nucleo_echo', 'board echo: Nucleo-F103RB'], ['board_rc_echo', 'board echo: Generic F103RC'], ['board_pill_showcase', 'Peripheral showcase (Blue Pill)'], ['board_maple_showcase', 'Peripheral showcase (Maple Mini)'], ['board_nucleo_showcase', 'Peripheral showcase (Nucleo-F103RB)'], ['board_rc_showcase', 'Peripheral showcase (Generic F103RC)'], ['board_pill_rtc', 'board: Blue Pill'], ['board_maple_rtc', 'board: Maple Mini'], ['board_nucleo_rtc', 'board: Nucleo-F103RB'], ['board_rc_rtc', 'board: Generic F103RC'], ['hd_fsmc', 'HD desk (F103RC)'], ['can_dual', 'CAN2 tx id=']]) {
    test(`${preset} loads and prints`, async ({ page }) => {
      page.on('console', msg => { if (msg.type() === 'error') console.log('BROWSER ERR:', msg.text()); });
      await page.goto('http://localhost:8765/');
      await page.selectOption('#presetSelect', preset);
      await page.click('#loadPresetBtn');
      await page.click('#runBtn');
      await page.waitForFunction(
        (n) => (document.querySelector('#terminal')?.innerText || '').includes(n),
        needle, { timeout: 120000 });
      const term = await page.$eval('#terminal', el => el.innerText);
      expect(term).toContain(needle);
    });
  }
  test('usb_cdc enumerates and echoes live', async ({ page }) => {
    page.on('console', msg => { if (msg.type() === 'error') console.log('BROWSER ERR:', msg.text()); });
    await page.goto('http://localhost:8765/');
    await page.selectOption('#presetSelect', 'usb_cdc');
    await page.click('#loadPresetBtn');
    await page.click('#runBtn');
    await page.click('#usbEnumBtn');
    await page.waitForFunction(
      (n) => (document.querySelector('#terminal')?.innerText || '').includes(n),
      'enumerated — CDC serial live', { timeout: 120000 });
    await page.fill('#usbEchoInput', 'Hi');
    await page.click('#usbEchoBtn');
    await page.waitForFunction(
      (n) => (document.querySelector('#terminal')?.innerText || '').includes(n),
      'USB EP1 echo: "Hi"', { timeout: 120000 });
    const term = await page.$eval('#terminal', el => el.innerText);
    expect(term).toContain('config descriptor (68B, 2 packets)');
  });
  test('usb_serial enumerates and echoes live (real Arduino stack)', async ({ page }) => {
    page.on('console', msg => { if (msg.type() === 'error') console.log('BROWSER ERR:', msg.text()); });
    await page.goto('http://localhost:8765/');
    await page.selectOption('#presetSelect', 'usb_serial');
    await page.click('#loadPresetBtn');
    await page.click('#runBtn');
    await page.click('#usbEnumBtn');
    await page.waitForFunction(
      (n) => (document.querySelector('#terminal')?.innerText || '').includes(n),
      'enumerated — CDC serial live', { timeout: 120000 });
    await page.fill('#usbEchoInput', 'Hi');
    await page.click('#usbEchoBtn');
    await page.waitForFunction(
      (n) => (document.querySelector('#terminal')?.innerText || '').includes(n),
      'USB EP2 echo: "Hi"', { timeout: 120000 });
    const term = await page.$eval('#terminal', el => el.innerText);
    expect(term).toContain('config descriptor (67B, 2 packets)');
  });
  test('otg_cdc enumerates and echoes live (F105 OTG_FS)', async ({ page }) => {
    page.on('console', msg => { if (msg.type() === 'error') console.log('BROWSER ERR:', msg.text()); });
    await page.goto('http://localhost:8765/');
    await page.selectOption('#presetSelect', 'otg_cdc');
    await page.click('#loadPresetBtn');
    await page.click('#runBtn');
    await page.click('#usbEnumBtn');
    await page.waitForFunction(
      (n) => (document.querySelector('#terminal')?.innerText || '').includes(n),
      'enumerated — CDC serial live', { timeout: 120000 });
    await page.fill('#usbEchoInput', 'Hi');
    await page.click('#usbEchoBtn');
    await page.waitForFunction(
      (n) => (document.querySelector('#terminal')?.innerText || '').includes(n),
      'USB EP1 echo: "Hi"', { timeout: 120000 });
    const term = await page.$eval('#terminal', el => el.innerText);
    expect(term).toContain('config descriptor (75B, 2 packets)');
  });
  test('dfu downloads and manifests live (Maple DFU bootloader)', async ({ page }) => {
    page.on('console', msg => { if (msg.type() === 'error') console.log('BROWSER ERR:', msg.text()); });
    await page.goto('http://localhost:8765/');
    await page.selectOption('#presetSelect', 'dfu');
    await page.click('#loadPresetBtn');
    await page.click('#runBtn');
    await page.click('#usbEnumBtn');
    await page.waitForFunction(
      (n) => (document.querySelector('#terminal')?.innerText || '').includes(n),
      'DFU: manifest complete.', { timeout: 120000 });
    const status = await page.$eval('#usbStatus', el => el.innerText);
    expect(status).toContain('DFU manifest complete');
  });
  test('dfu downloads a user .bin file live', async ({ page }) => {
    const { writeFileSync, rmSync } = await import('fs');
    const img = Buffer.alloc(100);
    for (let i = 0; i < 100; i++) img[i] = (0xE0 + i) & 0xFF;
    writeFileSync('/tmp/dfu-small.bin', img);
    try {
      page.on('console', msg => { if (msg.type() === 'error') console.log('BROWSER ERR:', msg.text()); });
      await page.goto('http://localhost:8765/');
      await page.selectOption('#presetSelect', 'dfu');
      await page.click('#loadPresetBtn');
      await page.click('#runBtn');
      await page.locator('#dfuFileInput').setInputFiles('/tmp/dfu-small.bin');
      await page.click('#dfuBtn');
      await page.waitForFunction(
        (n) => (document.querySelector('#terminal')?.innerText || '').includes(n),
        '100/100B downloaded', { timeout: 120000 });
      await page.waitForFunction(
        (n) => (document.querySelector('#terminal')?.innerText || '').includes(n),
        'DFU: manifest complete.', { timeout: 120000 });
    } finally {
      rmSync('/tmp/dfu-small.bin', { force: true });
    }
  });
  test('otg_host enumerates and echoes live (F105 HCD)', async ({ page }) => {
    page.on('console', msg => { if (msg.type() === 'error') console.log('BROWSER ERR:', msg.text()); });
    await page.goto('http://localhost:8765/');
    await page.selectOption('#presetSelect', 'otg_host');
    await page.click('#loadPresetBtn');
    await page.click('#runBtn');
    await page.waitForFunction(
      (n) => (document.querySelector('#terminal')?.innerText || '').includes(n),
      'bulk echo "Hi" fed back', { timeout: 120000 });
    // Firmware-verified completion: the HCD reached trace 8 (bulk echo
    // bytes matched on-device); the page shows it in the USB status.
    await page.waitForFunction(
      () => (document.querySelector('#usbStatus')?.innerText || '').includes('done'),
      null, { timeout: 120000 });
    const status = await page.$eval('#usbStatus', el => el.innerText);
    expect(status).toContain('done');
  });
  test('i2c_slave writes and reads live', async ({ page }) => {
    page.on('console', msg => { if (msg.type() === 'error') console.log('BROWSER ERR:', msg.text()); });
    await page.goto('http://localhost:8765/');
    await page.selectOption('#presetSelect', 'i2c_slave');
    await page.click('#loadPresetBtn');
    await page.click('#runBtn');
    await page.click('#i2cWriteBtn');
    await page.waitForFunction(
      (n) => (document.querySelector('#terminal')?.innerText || '').includes(n),
      'rx=2:', { timeout: 120000 });
    await page.click('#i2cReadBtn');
    await page.waitForFunction(
      (n) => (document.querySelector('#terminal')?.innerText || '').includes(n),
      'I2C host read: 48 69', { timeout: 120000 });
  });
  test('speed selector paces at real-time 1x (72MHz) and 2x is no slower', async ({ page }) => {
    page.on('console', msg => { if (msg.type() === 'error') console.log('BROWSER ERR:', msg.text()); });
    await page.goto('http://localhost:8765/');
    // echo = STM32duino firmware at 72MHz PLL (blink.bin is bare-metal
    // HSI 8MHz — pacing correctly tracks whichever clock is modelled).
    await page.selectOption('#presetSelect', 'echo');
    await page.click('#loadPresetBtn');
    await page.selectOption('#speedSel', '1');
    await page.click('#runBtn');
    const readInst = () => page.$eval('#instCount', el => parseInt((el.textContent || '').replace(/[^0-9]/g, ''), 10));
    await page.waitForTimeout(1500); // boot + PLL settle (sysclk 8MHz -> 72MHz)
    const measure = async () => {
      const i0 = await readInst(); const t0 = Date.now();
      await page.waitForTimeout(2000);
      const i1 = await readInst();
      return (i1 - i0) / ((Date.now() - t0) / 1000);
    };
    const rate1 = await measure();
    // 1x target = 72M instr/s; band absorbs display throttle + host jitter.
    expect(rate1).toBeGreaterThan(35e6);
    expect(rate1).toBeLessThan(115e6);
    await page.selectOption('#speedSel', '2');
    await page.waitForTimeout(700);
    const rate2 = await measure();
    expect(rate2).toBeGreaterThanOrEqual(rate1 * 0.95);
  });
});
