import { test, expect, type Browser, type Page } from '@playwright/test'

interface AudioStats {
  sent: number
  received: number
  decoded: number
  captureDropped: number
  decodeDropped: number
  pendingDropped: number
  playbackResets: number
  socketDropped: number
  jitterMs: number
  outputLatencyMs: number
}

interface VideoStats {
  sent: number
  received: number
  skipped: number
  encodeFailures: number
  lastBytes: number
  maxBytes: number
}

async function readAudioStats(page: Page): Promise<AudioStats> {
  const note = page.locator('.network-note')
  return {
    sent: Number(await note.getAttribute('data-audio-sent')),
    received: Number(await note.getAttribute('data-audio-received')),
    decoded: Number(await note.getAttribute('data-audio-decoded')),
    captureDropped: Number(await note.getAttribute('data-audio-capture-dropped')),
    decodeDropped: Number(await note.getAttribute('data-audio-decode-dropped')),
    pendingDropped: Number(await note.getAttribute('data-audio-pending-dropped')),
    playbackResets: Number(await note.getAttribute('data-audio-playback-resets')),
    socketDropped: Number(await note.getAttribute('data-audio-socket-dropped')),
    jitterMs: Number(await note.getAttribute('data-audio-jitter-ms')),
    outputLatencyMs: Number(await note.getAttribute('data-audio-output-latency-ms')),
  }
}

async function readVideoStats(page: Page): Promise<VideoStats> {
  const note = page.locator('.network-note')
  return {
    sent: Number(await note.getAttribute('data-video-sent')),
    received: Number(await note.getAttribute('data-video-received')),
    skipped: Number(await note.getAttribute('data-video-skipped')),
    encodeFailures: Number(await note.getAttribute('data-video-encode-failures')),
    lastBytes: Number(await note.getAttribute('data-video-last-bytes')),
    maxBytes: Number(await note.getAttribute('data-video-max-bytes')),
  }
}

async function expectAudioFlow(page: Page): Promise<AudioStats> {
  await expect.poll(async () => {
    const stats = await readAudioStats(page)
    return stats.sent > 0 && stats.received > 0 && stats.decoded > 0
  }, { timeout: 30_000, message: 'Opus должен отправляться, приниматься и декодироваться' }).toBe(true)

  const before = await readAudioStats(page)
  await expect.poll(async () => {
    const stats = await readAudioStats(page)
    return stats.sent > before.sent && stats.received > before.received && stats.decoded > before.decoded
  }, { timeout: 15_000, message: 'Счётчики Opus должны продолжать расти' }).toBe(true)
  return readAudioStats(page)
}

async function expectRemoteVideo(page: Page): Promise<VideoStats> {
  const localId = await page.locator('.local-video-tile').getAttribute('data-local-user-id')
  const remoteTile = page.locator('.remote-video-tile')
  await expect(remoteTile).toHaveCount(1)
  const remoteId = await remoteTile.getAttribute('data-remote-user-id')
  expect(localId).toBeTruthy()
  expect(remoteId).toBeTruthy()
  expect(remoteId).not.toBe(localId)

  await expect.poll(async () => Number(await remoteTile.getAttribute('data-remote-frames')), {
    timeout: 30_000,
    message: 'Кадры должны приходить именно от удалённого userId',
  }).toBeGreaterThan(0)
  const image = remoteTile.locator('img')
  await expect(image).toBeVisible()
  await expect(image).toHaveAttribute('data-remote-user-id', remoteId ?? '')
  await expect.poll(() => image.evaluate((element) => (element as HTMLImageElement).naturalWidth)).toBeGreaterThan(0)

  await expect.poll(async () => {
    const stats = await readVideoStats(page)
    return stats.sent > 0 && stats.received > 0
  }, { timeout: 30_000, message: 'Оба клиента должны отправлять и принимать JPEG' }).toBe(true)
  const stats = await readVideoStats(page)
  expect(stats.lastBytes).toBeGreaterThan(0)
  expect(stats.lastBytes).toBeLessThanOrEqual(1300)
  expect(stats.maxBytes).toBeLessThanOrEqual(1300)
  expect(stats.encodeFailures).toBe(0)
  const receivedBytes = await image.evaluate(async (element) => {
    const response = await fetch((element as HTMLImageElement).src)
    return (await response.blob()).size
  })
  expect(receivedBytes).toBeGreaterThan(0)
  expect(receivedBytes).toBeLessThanOrEqual(1300)
  return stats
}

async function expectSingleAudioTrack(page: Page, echoCancellation?: boolean): Promise<void> {
  await expect.poll(() => page.evaluate(() => {
    const video = document.querySelector<HTMLVideoElement>('.local-video-tile video')
    const stream = video?.srcObject
    if (!(stream instanceof MediaStream)) return false
    const tracks = stream.getAudioTracks()
    return tracks.length === 1 && tracks[0].readyState === 'live'
  })).toBe(true)
  if (echoCancellation !== undefined) {
    await expect.poll(() => page.evaluate(() => {
      const video = document.querySelector<HTMLVideoElement>('.local-video-tile video')
      const stream = video?.srcObject
      if (!(stream instanceof MediaStream)) return undefined
      return stream.getAudioTracks()[0]?.getSettings().echoCancellation
    })).toBe(echoCancellation)
  }
}

async function readLoopNumber(page: Page, attribute: 'data-loop-position' | 'data-loop-duration') {
  return Number(await page.locator('.loop-status').getAttribute(attribute))
}

async function login(browser: Browser, username: string) {
  const context = await browser.newContext({ permissions: ['microphone', 'camera'] })
  const page = await context.newPage()
  await page.goto('/')
  if (username === 'soundcheck') await page.screenshot({ path: 'test-results/auth-desktop.png', fullPage: true })
  await page.getByLabel('Логин', { exact: true }).fill(username)
  await page.getByLabel('Пароль', { exact: true }).fill('test-pass-123')
  await page.getByRole('button', { name: 'Войти', exact: true }).click()
  await expect(page.getByRole('heading', { name: 'Выбери комнату' })).toBeVisible()
  return { context, page }
}

async function joinRoom(page: Page, name: string) {
  const card = page.locator('.room-card').filter({ hasText: name })
  await expect(card).toBeVisible()
  await card.getByRole('button', { name: `Войти в комнату ${name}` }).click()
  await page.getByRole('button', { name: 'Войти в репетицию' }).click()
  await expect(page.locator('.studio-room-title')).toContainText(name)
  await expect(page.locator('.connection-pill')).toContainText('В сети')
}

test('два пользователя: комната, чат, микрофон, камера, семплер и лупер', async ({ browser }) => {
  const errors: string[] = []
  const roomName = `Web проверка ${Date.now()}`
  const a = await login(browser, 'soundcheck')
  const b = await login(browser, 'guitarist')
  for (const page of [a.page, b.page]) {
    page.on('pageerror', (error) => errors.push(error.message))
    page.on('console', (message) => {
      if (message.type() === 'error') errors.push(message.text())
    })
  }

  await a.page.screenshot({ path: 'test-results/rooms-desktop.png', fullPage: true })
  await a.page.getByLabel('Название комнаты').fill(roomName)
  await a.page.getByRole('button', { name: 'Создать и войти' }).click()
  await a.page.getByRole('button', { name: 'Войти в репетицию' }).click()
  await expect(a.page.locator('.studio-room-title')).toContainText(roomName)
  await expect(a.page.locator('.connection-pill')).toContainText('В сети')

  await b.page.getByRole('button', { name: 'Обновить' }).click()
  await joinRoom(b.page, roomName)
  await expect(a.page.locator('.participant-row')).toHaveCount(2)
  await expect(b.page.locator('.participant-row')).toHaveCount(2)

  await a.page.getByPlaceholder('Сообщение…').fill('Проверка связи от soundcheck')
  await a.page.getByRole('button', { name: 'Отправить сообщение' }).click()
  await expect(b.page.locator('.chat-message')).toContainText('Проверка связи от soundcheck')
  await b.page.getByPlaceholder('Сообщение…').fill('Принято, guitarist на связи')
  await b.page.getByRole('button', { name: 'Отправить сообщение' }).click()
  await expect(a.page.locator('.chat-message').last()).toContainText('Принято, guitarist на связи')

  for (const page of [a.page, b.page]) {
    await page.getByRole('button', { name: 'Включить микрофон' }).click()
    await expect(page.getByRole('button', { name: 'Микрофон включён' })).toBeVisible()
    await page.getByRole('button', { name: 'Включить камеру' }).click()
    await expect(page.getByRole('button', { name: 'Камера включена' })).toBeVisible()
  }

  await expectSingleAudioTrack(a.page, true)
  await expectSingleAudioTrack(b.page, true)
  const inputOptions = a.page.getByLabel('Аудиовход').locator('option')
  await expect.poll(() => inputOptions.count()).toBeGreaterThan(0)
  if (await inputOptions.count() > 1) {
    const deviceId = await inputOptions.nth(1).getAttribute('value')
    expect(deviceId).toBeTruthy()
    await a.page.getByLabel('Аудиовход').selectOption(deviceId ?? '')
    await expect(a.page.locator('.media-panel')).toHaveAttribute('data-audio-device', deviceId ?? '')
    await expect.poll(() => a.page.evaluate(() => localStorage.getItem('fork-jam-audio-device'))).toBe(deviceId)
    await expectSingleAudioTrack(a.page)
  }
  await a.page.getByLabel('Режим входа').selectOption('music')
  await expectSingleAudioTrack(a.page, false)
  await expect.poll(() => a.page.evaluate(() => localStorage.getItem('fork-jam-audio-mode'))).toBe('music')
  await a.page.getByLabel('Режим входа').selectOption('voice')
  await expectSingleAudioTrack(a.page, true)

  const [audioA, audioB] = await Promise.all([expectAudioFlow(a.page), expectAudioFlow(b.page)])
  console.log(`Opus counters soundcheck: ${JSON.stringify(audioA)}; guitarist: ${JSON.stringify(audioB)}`)
  const [videoA, videoB] = await Promise.all([expectRemoteVideo(a.page), expectRemoteVideo(b.page)])
  console.log(`JPEG counters soundcheck: ${JSON.stringify(videoA)}; guitarist: ${JSON.stringify(videoB)}`)

  await a.page.locator('.sample-pad').first().click()
  await a.page.getByRole('button', { name: 'Запись', exact: true }).click()
  await expect(a.page.locator('.loop-status')).toContainText('Запись')
  await a.page.waitForTimeout(1300)
  await a.page.getByRole('button', { name: 'Стоп запись' }).click()
  const loopStatus = a.page.locator('.loop-status')
  await expect(loopStatus).toHaveAttribute('data-loop-state', 'playing')
  await expect(loopStatus).toContainText('/')
  const duration = await readLoopNumber(a.page, 'data-loop-duration')
  expect(duration).toBeGreaterThan(1.1)
  expect(duration).toBeLessThan(3)

  await a.page.getByRole('button', { name: 'Пауза' }).click()
  await expect(loopStatus).toHaveAttribute('data-loop-state', 'paused')
  const pausedPosition = await readLoopNumber(a.page, 'data-loop-position')
  await a.page.waitForTimeout(450)
  expect(await readLoopNumber(a.page, 'data-loop-position')).toBeCloseTo(pausedPosition, 3)
  expect(await readLoopNumber(a.page, 'data-loop-duration')).toBeCloseTo(duration, 3)

  await a.page.getByRole('button', { name: 'Пуск', exact: true }).click()
  await expect(loopStatus).toHaveAttribute('data-loop-state', 'playing')
  await expect.poll(() => readLoopNumber(a.page, 'data-loop-position')).toBeGreaterThan(pausedPosition + 0.05)
  expect(await readLoopNumber(a.page, 'data-loop-duration')).toBeCloseTo(duration, 3)
  console.log(`Loop duration: ${duration.toFixed(3)} s; paused at: ${pausedPosition.toFixed(3)} s`)

  await Promise.all([expectRemoteVideo(a.page), expectRemoteVideo(b.page)])
  await Promise.all([expectAudioFlow(a.page), expectAudioFlow(b.page)])
  for (const page of [a.page, b.page]) {
    await expect(page.locator('body')).not.toContainText('JPEG кадр не удалось')
    await expect(page.locator('.studio-error').filter({ hasText: 'JPEG' })).toHaveCount(0)
  }
  await a.page.screenshot({ path: 'test-results/studio-desktop.png', fullPage: true })

  await a.page.setViewportSize({ width: 375, height: 812 })
  await expect(a.page.locator('.sample-pad').first()).toBeVisible()
  const overflow = await a.page.evaluate(() => document.documentElement.scrollWidth > document.documentElement.clientWidth)
  expect(overflow).toBe(false)
  await a.page.screenshot({ path: 'test-results/studio-mobile.png', fullPage: true })

  expect(errors).toEqual([])
  await a.context.close()
  await b.context.close()
})
