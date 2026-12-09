import { test, expect, type Page } from '@playwright/test'
import { createMockState, installLocalApi, seedSession } from './local-api'

const LOCAL_USER_ID = '00000000-0000-4000-8000-000000000001'
const REMOTE_USER_ID = '00000000-0000-4000-8000-000000000002'
const ROOM_ID = '00000000-0000-4000-8000-000000000010'

interface StudioMock {
  videoPayloadSizes: number[]
  audioPayloadSizes: number[]
  audioConstraints: Array<MediaTrackConstraints | boolean | undefined>
  mediaStreams: MediaStream[]
  jpegAttempts: number[]
}

function readMock(page: Page) {
  return page.evaluate(() => (window as unknown as { __studioMock: StudioMock }).__studioMock)
}

async function installMockMediaTransport(page: Page) {
  await page.addInitScript(({ localUserId, remoteUserId, roomId }) => {
    const mock: StudioMock = {
      videoPayloadSizes: [],
      audioPayloadSizes: [],
      audioConstraints: [],
      mediaStreams: [],
      jpegAttempts: [],
    }
    Object.assign(window, { __studioMock: mock })

    const localUuid = localUserId.replace(/-/g, '')
    const remoteUuid = remoteUserId.replace(/-/g, '')
    const roomUuid = roomId.replace(/-/g, '')
    const room = {
      id: roomId,
      name: 'Открытый джем',
      owner: 'user-1',
      participants: 2,
      max_participants: 8,
      password_protected: false,
    }
    const localParticipant = { user_id: localUserId, display_name: 'Локальный', muted: true, gain: 1 }
    const remoteParticipant = { user_id: remoteUserId, display_name: 'Удалённый', muted: false, gain: 1 }

    class LocalWebSocket {
      static readonly CONNECTING = 0
      static readonly OPEN = 1
      static readonly CLOSING = 2
      static readonly CLOSED = 3
      readonly CONNECTING = 0
      readonly OPEN = 1
      readonly CLOSING = 2
      readonly CLOSED = 3
      readonly bufferedAmount = 0
      readonly extensions = ''
      readonly protocol = ''
      binaryType: BinaryType = 'arraybuffer'
      readyState = 0
      onopen: ((event: Event) => void) | null = null
      onmessage: ((event: MessageEvent) => void) | null = null
      onerror: ((event: Event) => void) | null = null
      onclose: ((event: CloseEvent) => void) | null = null
      readonly url: string

      constructor(url: string) {
        this.url = url
        setTimeout(() => {
          this.readyState = 1
          this.onopen?.(new Event('open'))
          if (!this.url.includes('/ws/room/')) return
          this.emit({ type: 'welcome', room, you: localParticipant, media_port: 0 })
          this.emit({ type: 'participants', list: [localParticipant, remoteParticipant] })
        }, 0)
      }

      emit(message: object) {
        this.onmessage?.(new MessageEvent('message', { data: JSON.stringify(message) }))
      }

      send(data: unknown) {
        if (!this.url.includes('/ws/media/')) return
        const bytes = data instanceof ArrayBuffer
          ? new Uint8Array(data)
          : ArrayBuffer.isView(data)
            ? new Uint8Array(data.buffer, data.byteOffset, data.byteLength)
            : null
        if (!bytes || bytes.byteLength < 49) return
        const kind = bytes[4]
        if (kind !== 1 && kind !== 2) return
        const payloadSize = bytes.byteLength - 49
        if (kind === 1) mock.audioPayloadSizes.push(payloadSize)
        else mock.videoPayloadSizes.push(payloadSize)

        // Return the real encoded packet under the other participant's UUID.
        // The production self-packet filter and remote-user mapping stay active.
        const loopback = bytes.slice().buffer as ArrayBuffer
        const packet = new Uint8Array(loopback)
        for (let index = 0; index < 16; index += 1) {
          packet[21 + index] = Number.parseInt(remoteUuid.slice(index * 2, index * 2 + 2), 16)
        }
        if (localUuid.length !== 32 || roomUuid.length !== 32) throw new Error('Invalid mock UUID')
        setTimeout(() => {
          if (this.readyState === 1) this.onmessage?.(new MessageEvent('message', { data: loopback }))
        }, 0)
      }

      close() {
        this.readyState = 3
        this.onclose?.(new CloseEvent('close'))
      }
      addEventListener() {}
      removeEventListener() {}
      dispatchEvent() { return true }
    }
    window.WebSocket = LocalWebSocket as unknown as typeof WebSocket

    const getUserMedia = navigator.mediaDevices.getUserMedia.bind(navigator.mediaDevices)
    navigator.mediaDevices.getUserMedia = async (constraints) => {
      if (constraints && typeof constraints.audio === 'object') mock.audioConstraints.push(structuredClone(constraints.audio))
      else mock.audioConstraints.push(constraints?.audio)
      const stream = await getUserMedia(constraints)
      mock.mediaStreams.push(stream)
      return stream
    }

    const originalToBlob = HTMLCanvasElement.prototype.toBlob
    HTMLCanvasElement.prototype.toBlob = function (callback, type, quality) {
      if (type === 'image/jpeg') {
        mock.jpegAttempts.push(this.width)
        if (this.width > 64) {
          // Force every large profile to exceed the server limit. Only the
          // genuine small JPEGs produced below are allowed onto the transport.
          callback(new Blob([new Uint8Array(1800)], { type: 'image/jpeg' }))
          return
        }
      }
      return originalToBlob.call(this, callback, type, quality)
    }
  }, { localUserId: LOCAL_USER_ID, remoteUserId: REMOTE_USER_ID, roomId: ROOM_ID })
}

async function expectLiveAudioTracks(page: Page, count: number) {
  await expect.poll(() => page.evaluate(() => {
    const mock = (window as unknown as { __studioMock: StudioMock }).__studioMock
    return mock.mediaStreams.flatMap((stream) => stream.getAudioTracks()).filter((track) => track.readyState === 'live').length
  })).toBe(count)
}

test('локальная студия: JPEG fallback, remote userId, Opus, выбор входа, семплер и лупер', async ({ page }) => {
  const state = createMockState()
  const errors: string[] = []
  page.on('pageerror', (error) => errors.push(error.message))
  page.on('console', (message) => { if (message.type() === 'error') errors.push(message.text()) })
  await installLocalApi(page, state)
  await seedSession(page, state)
  await installMockMediaTransport(page)

  await page.goto('/?room=room-open')
  await page.getByRole('button', { name: 'Войти в репетицию' }).click()
  await expect(page.locator('.connection-pill')).toContainText('В сети')
  await expect(page.locator('.participant-row')).toHaveCount(2)

  await page.getByRole('button', { name: 'Включить микрофон' }).click()
  await expect(page.getByRole('button', { name: 'Микрофон включён' })).toBeVisible()
  await page.getByRole('button', { name: 'Включить камеру' }).click()
  await expect(page.getByRole('button', { name: 'Камера включена' })).toBeVisible()
  await expectLiveAudioTracks(page, 1)

  await expect.poll(async () => (await readMock(page)).videoPayloadSizes.length, { timeout: 30_000 }).toBeGreaterThan(2)
  const videoSizes = (await readMock(page)).videoPayloadSizes
  expect(videoSizes.every((size) => size > 0 && size <= 1300)).toBe(true)
  expect((await readMock(page)).jpegAttempts.some((width) => width <= 64)).toBe(true)
  await expect(page.locator('.network-note')).toHaveAttribute('data-video-max-bytes', /^(?:[1-9]\d{0,2}|1[0-2]\d{2}|1300)$/)
  const videoWidth = Number(await page.locator('.media-panel').getAttribute('data-video-width'))
  expect(videoWidth).toBeGreaterThan(0)
  expect(videoWidth).toBeLessThanOrEqual(64)
  console.log(`Local JPEG: ${videoSizes.length} кадров, максимум ${Math.max(...videoSizes)} Б, профиль ${videoWidth}px, попытки ${(await readMock(page)).jpegAttempts.join('→')}`)
  await expect(page.locator('.network-note')).toHaveAttribute('data-video-encode-failures', '0')

  const remoteTile = page.locator('.remote-video-tile')
  await expect(remoteTile).toHaveAttribute('data-remote-user-id', REMOTE_USER_ID)
  await expect.poll(async () => Number(await remoteTile.getAttribute('data-remote-frames'))).toBeGreaterThan(0)
  await expect(remoteTile.locator('img')).toHaveAttribute('data-remote-user-id', REMOTE_USER_ID)
  await expect(page.locator('.local-video-tile')).toHaveAttribute('data-local-user-id', LOCAL_USER_ID)
  await expect.poll(() => remoteTile.locator('img').evaluate((image) => (image as HTMLImageElement).naturalWidth)).toBeGreaterThan(0)

  await expect.poll(async () => {
    const note = page.locator('.network-note')
    return Number(await note.getAttribute('data-audio-sent')) > 0
      && Number(await note.getAttribute('data-audio-received')) > 0
      && Number(await note.getAttribute('data-audio-decoded')) > 0
  }, { timeout: 30_000 }).toBe(true)
  expect((await readMock(page)).audioPayloadSizes.every((size) => size > 0 && size <= 1024)).toBe(true)
  const audioNote = page.locator('.network-note')
  console.log(`Local Opus: sent=${await audioNote.getAttribute('data-audio-sent')}, received=${await audioNote.getAttribute('data-audio-received')}, decoded=${await audioNote.getAttribute('data-audio-decoded')}, jitter=${await audioNote.getAttribute('data-audio-jitter-ms')}ms, output=${await audioNote.getAttribute('data-audio-output-latency-ms')}ms`)

  const inputOptions = page.getByLabel('Аудиовход').locator('option')
  await expect.poll(() => inputOptions.count()).toBeGreaterThan(0)
  if (await inputOptions.count() > 1) {
    const deviceId = await inputOptions.nth(1).getAttribute('value')
    expect(deviceId).toBeTruthy()
    await page.getByLabel('Аудиовход').selectOption(deviceId ?? '')
    await expect.poll(async () => {
      const constraints = (await readMock(page)).audioConstraints.at(-1)
      return typeof constraints === 'object' && JSON.stringify(constraints.deviceId) === JSON.stringify({ exact: deviceId })
    }).toBe(true)
    await expectLiveAudioTracks(page, 1)
  }

  await page.getByLabel('Режим входа').selectOption('music')
  await expect.poll(async () => {
    const constraints = (await readMock(page)).audioConstraints.at(-1)
    return typeof constraints === 'object'
      && constraints.echoCancellation === false
      && constraints.noiseSuppression === false
      && constraints.autoGainControl === false
  }).toBe(true)
  await expectLiveAudioTracks(page, 1)
  await expect.poll(() => page.evaluate(() => localStorage.getItem('fork-jam-audio-mode'))).toBe('music')

  await page.getByLabel('Режим входа').selectOption('voice')
  await expect.poll(async () => {
    const constraints = (await readMock(page)).audioConstraints.at(-1)
    return typeof constraints === 'object'
      && constraints.echoCancellation === true
      && constraints.noiseSuppression === true
      && constraints.autoGainControl === false
  }).toBe(true)
  await expectLiveAudioTracks(page, 1)

  await page.getByRole('button', { name: 'Микрофон включён' }).click()
  await expectLiveAudioTracks(page, 0)
  await page.getByRole('button', { name: 'Включить микрофон' }).click()
  await expectLiveAudioTracks(page, 1)

  await page.locator('.sample-pad').first().click()
  await page.getByRole('button', { name: 'Запись', exact: true }).click()
  await expect(page.locator('.loop-status')).toHaveAttribute('data-loop-state', 'recording')
  await page.waitForTimeout(500)
  await page.getByRole('button', { name: 'Стоп запись' }).click()
  await expect(page.locator('.loop-status')).toHaveAttribute('data-loop-state', 'playing')
  expect(Number(await page.locator('.loop-status').getAttribute('data-loop-duration'))).toBeGreaterThan(0.3)
  await page.screenshot({ path: 'test-results/local-studio-media-desktop.png', fullPage: true })

  await page.setViewportSize({ width: 375, height: 812 })
  await expect(page.getByLabel('Аудиовход')).toBeVisible()
  await expect(page.locator('.sample-pad').first()).toBeVisible()
  expect(await page.evaluate(() => document.documentElement.scrollWidth > document.documentElement.clientWidth)).toBe(false)
  await page.screenshot({ path: 'test-results/local-studio-media-mobile.png', fullPage: true })
  await expect(page.locator('body')).not.toContainText('JPEG кадр не удалось')
  expect(errors).toEqual([])
})
