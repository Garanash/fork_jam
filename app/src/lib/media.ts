/// <reference types="dom-webcodecs" />

import { mediaSocketUrl } from './api'

export interface LoopState {
  status: 'empty' | 'recording' | 'playing' | 'paused'
  position: number
  duration: number
  source: 'input' | 'bus'
}

export type AudioInputMode = 'voice' | 'music'

export interface AudioNetworkStats {
  sent: number
  received: number
  decodedScheduled: number
  captureDropped: number
  decodeDropped: number
  pendingDropped: number
  playbackResets: number
  socketDropped: number
  jitterBufferMs: number
  outputLatencyMs: number
}

export interface VideoNetworkStats {
  sent: number
  received: number
  skipped: number
  encodeFailures: number
  lastBytes: number
  maxBytes: number
  width: number
  height: number
  quality: number
}

export interface StudioMediaCallbacks {
  onRemoteFrame(userId: string, url: string): void
  onRemoteFrameRemove(userId: string): void
  onLocalStream(stream: MediaStream | null): void
  onError(message: string): void
  onNetworkState(
    state: 'disconnected' | 'connected' | 'unsupported' | 'error',
    detail?: string,
  ): void
  onAudioLevel(level: number): void
  onAudioStats(stats: AudioNetworkStats): void
  onVideoStats(stats: VideoNetworkStats): void
  onLoopState(state: LoopState): void
}

type LoopSource = LoopState['source']
type LoopStatus = LoopState['status']

interface JamPacket {
  kind: number
  userId: string
  sequence: number
  timestamp: bigint
  payload: Uint8Array
}

interface RemotePeer {
  userId: string
  decoder: AudioDecoder | null
  gain: GainNode | null
  nextPlayTime: number
  scheduledSources: Map<AudioBufferSourceNode, number>
  videoUrl: string | null
}

interface PendingAudioPacket {
  userId: string
  payload: Uint8Array
  timestamp: bigint
}

// MediaStreamTrackProcessor is implemented by Chromium but is absent from
// both lib.dom.d.ts and the currently installed @types/dom-webcodecs.
interface MediaStreamTrackProcessor {
  readonly readable: ReadableStream<AudioData>
}

declare const MediaStreamTrackProcessor: {
  new(init: { track: MediaStreamTrack }): MediaStreamTrackProcessor
}

const JAM_HEADER_SIZE = 49
const JAM_MAGIC = [0x4a, 0x41, 0x4d, 0x31]
const JAM_AUDIO = 1
const JAM_VIDEO = 2
const MAX_AUDIO_PAYLOAD = 1024
const MAX_VIDEO_PAYLOAD = 1300
const SAMPLE_RATE = 48000
const CHANNELS = 2
const FRAMES_PER_CHUNK = 240
const CHUNK_DURATION = 5000
const MAX_OPUS_PACKET_DURATION = 120000
const AUDIO_STATS_INTERVAL = 750
const MAX_PENDING_AUDIO_PACKETS = 12 // 60 ms at 5 ms per packet, matching the jitter target.
const PLAYBACK_DELAY = 0.06
const MIN_PLAYBACK_AHEAD = 0.015
const MAX_PLAYBACK_AHEAD = 0.18
const MAX_SOCKET_BUFFERED_BYTES = 8192
const VIDEO_PROFILES = [
  { width: 320, height: 240, quality: 0.65 },
  { width: 320, height: 240, quality: 0.45 },
  { width: 320, height: 240, quality: 0.3 },
  { width: 240, height: 180, quality: 0.5 },
  { width: 240, height: 180, quality: 0.35 },
  { width: 160, height: 120, quality: 0.45 },
  { width: 160, height: 120, quality: 0.3 },
  { width: 112, height: 84, quality: 0.4 },
  { width: 80, height: 60, quality: 0.35 },
  { width: 64, height: 48, quality: 0.3 },
  { width: 48, height: 36, quality: 0.25 },
  { width: 32, height: 24, quality: 0.2 },
  { width: 24, height: 18, quality: 0.15 },
] as const
const PAD_COUNT = 8
const MAX_LOOP_SECONDS = 120

function errorMessage(error: unknown): string {
  return error instanceof Error ? error.message : String(error)
}

function parseUuid(value: string): Uint8Array {
  const hex = value.replace(/-/g, '').toLowerCase()
  if (!/^[0-9a-f]{32}$/.test(hex)) {
    throw new Error(`Некорректный UUID: ${value}`)
  }
  const bytes = new Uint8Array(16)
  for (let index = 0; index < 16; index += 1) {
    bytes[index] = Number.parseInt(hex.slice(index * 2, index * 2 + 2), 16)
  }
  return bytes
}

function uuidToString(bytes: Uint8Array): string {
  const hex = Array.from(bytes, (byte) => byte.toString(16).padStart(2, '0')).join('')
  return `${hex.slice(0, 8)}-${hex.slice(8, 12)}-${hex.slice(12, 16)}-${hex.slice(16, 20)}-${hex.slice(20)}`
}

function sameBytes(left: Uint8Array, right: Uint8Array): boolean {
  return left.length === right.length && left.every((value, index) => value === right[index])
}

function parseJamPacket(buffer: ArrayBuffer): JamPacket | null {
  if (buffer.byteLength < JAM_HEADER_SIZE) return null
  const bytes = new Uint8Array(buffer)
  if (!JAM_MAGIC.every((value, index) => bytes[index] === value)) return null
  const kind = bytes[4]
  if (kind !== JAM_AUDIO && kind !== JAM_VIDEO) return null
  const view = new DataView(buffer)
  return {
    kind,
    userId: uuidToString(bytes.subarray(21, 37)),
    sequence: view.getUint32(37, false),
    timestamp: view.getBigUint64(41, false),
    payload: bytes.subarray(JAM_HEADER_SIZE),
  }
}

function copyAudioChannel(data: AudioData, channel: number, target: Float32Array): void {
  data.copyTo(target, { planeIndex: channel, format: 'f32-planar' })
}

function canvasJpeg(canvas: HTMLCanvasElement, quality: number): Promise<Blob | null> {
  return new Promise((resolve) => canvas.toBlob(resolve, 'image/jpeg', quality))
}

/** Browser media engine for JAM1 audio/video and local studio monitoring. */
export class StudioMedia {
  private readonly callbacks: StudioMediaCallbacks
  private closed = false
  private ws: WebSocket | null = null
  private roomUuid: Uint8Array | null = null
  private userUuid: Uint8Array | null = null
  private sequence = 0
  private readonly audioStats: AudioNetworkStats = {
    sent: 0,
    received: 0,
    decodedScheduled: 0,
    captureDropped: 0,
    decodeDropped: 0,
    pendingDropped: 0,
    playbackResets: 0,
    socketDropped: 0,
    jitterBufferMs: 0,
    outputLatencyMs: 0,
  }
  private readonly videoStats: VideoNetworkStats = {
    sent: 0,
    received: 0,
    skipped: 0,
    encodeFailures: 0,
    lastBytes: 0,
    maxBytes: 0,
    width: 0,
    height: 0,
    quality: 0,
  }
  private audioStatsTimer: ReturnType<typeof setTimeout> | null = null
  private lastAudioStatsEmit = 0

  private audioContext: AudioContext | null = null
  private audioInit: Promise<void> | null = null
  private mixedDestination: MediaStreamAudioDestinationNode | null = null
  private inputDestination: MediaStreamAudioDestinationNode | null = null
  private mixedBus: GainNode | null = null
  private monitorGain: GainNode | null = null
  private micGain: GainNode | null = null
  private loopGain: GainNode | null = null
  private analyser: AnalyserNode | null = null
  private levelData: Float32Array<ArrayBuffer> | null = null
  private levelFrame: number | null = null
  private lastLevelTime = 0

  private encoder: AudioEncoder | null = null
  private trackProcessor: MediaStreamTrackProcessor | null = null
  private captureReader: ReadableStreamDefaultReader<AudioData> | null = null
  private captureLeft = new Float32Array(FRAMES_PER_CHUNK)
  private captureRight = new Float32Array(FRAMES_PER_CHUNK)
  private captureFill = 0
  private captureTimestamp = 0

  private microphoneStream: MediaStream | null = null
  private microphoneSource: MediaStreamAudioSourceNode | null = null
  private microphoneMuted = false
  private microphoneVolume = 1
  private microphoneDeviceId = ''
  private microphoneMode: AudioInputMode = 'voice'
  private microphoneOperation = 0

  private cameraStream: MediaStream | null = null
  private cameraVideo: HTMLVideoElement | null = null
  private cameraCanvas: HTMLCanvasElement | null = null
  private cameraTimer: ReturnType<typeof setInterval> | null = null
  private cameraBusy = false
  private cameraGeneration = 0
  private cameraProfileIndex = 0

  private readonly padBuffers: Array<AudioBuffer | null> = Array(PAD_COUNT).fill(null)
  private readonly padSources: Array<AudioBufferSourceNode | null> = Array(PAD_COUNT).fill(null)
  private readonly padGains: Array<GainNode | null> = Array(PAD_COUNT).fill(null)
  private readonly padVolumes: number[] = Array(PAD_COUNT).fill(1)

  private readonly remotes = new Map<string, RemotePeer>()
  private readonly pendingAudio: PendingAudioPacket[] = []
  private readonly errorTimes = new Map<string, number>()
  private readonly unsupportedDetails = new Set<string>()

  private recorder: MediaRecorder | null = null
  private loopOperation = 0
  private loopStatus: LoopStatus = 'empty'
  private loopPosition = 0
  private loopSourceKind: LoopSource = 'input'
  private loopBuffer: AudioBuffer | null = null
  private loopNode: AudioBufferSourceNode | null = null
  private loopOffset = 0
  private loopStartedAt = 0
  private recordingStartedAt = 0
  private recordingTimeout: ReturnType<typeof setTimeout> | null = null
  private loopTicker: ReturnType<typeof setInterval> | null = null

  constructor(callbacks: StudioMediaCallbacks) {
    this.callbacks = callbacks
  }

  async connect(roomId: string, userId: string, token: string): Promise<void> {
    if (this.closed) throw new Error('Медиадвижок уже закрыт')
    let roomUuid: Uint8Array
    let userUuid: Uint8Array
    try {
      roomUuid = parseUuid(roomId)
      userUuid = parseUuid(userId)
    } catch (error) {
      const message = errorMessage(error)
      this.reportError(message, 'uuid')
      throw error
    }

    this.disconnectSocket()
    this.clearRemotes()
    this.roomUuid = roomUuid
    this.userUuid = userUuid
    this.sequence = 0
    this.resetAudioStats()
    this.resetVideoStats()

    const socket = new WebSocket(mediaSocketUrl(uuidToString(roomUuid), token))
    socket.binaryType = 'arraybuffer'
    this.ws = socket

    await new Promise<void>((resolve, reject) => {
      let settled = false
      socket.onopen = () => {
        if (this.ws !== socket || this.closed) return
        settled = true
        this.callbacks.onNetworkState('connected')
        resolve()
      }
      socket.onmessage = (event: MessageEvent<unknown>) => {
        if (this.ws !== socket || this.closed) return
        if (event.data instanceof ArrayBuffer) {
          this.handleArrayBuffer(event.data)
        } else if (event.data instanceof Blob) {
          void event.data.arrayBuffer().then((buffer) => {
            if (!this.closed && this.ws === socket) this.handleArrayBuffer(buffer)
          }).catch((error: unknown) => {
            this.reportError(`Не удалось прочитать медиапакет: ${errorMessage(error)}`, 'packet-read')
          })
        }
      }
      socket.onerror = () => {
        if (this.ws !== socket || this.closed) return
        const message = 'Ошибка медиасоединения'
        this.callbacks.onNetworkState('error', message)
        this.reportError(message, 'socket-error')
        if (!settled) {
          settled = true
          reject(new Error(message))
        }
      }
      socket.onclose = (event) => {
        if (this.ws !== socket || this.closed) return
        this.ws = null
        this.callbacks.onNetworkState('disconnected', event.reason || undefined)
        if (!settled) {
          settled = true
          const message = `Медиасоединение закрыто (${event.code})`
          this.reportError(message, 'socket-close')
          reject(new Error(message))
        }
      }
    })
  }

  async ensureAudio(): Promise<void> {
    if (this.closed) throw new Error('Медиадвижок уже закрыт')
    if (!this.audioInit) this.audioInit = this.initializeAudio()
    try {
      await this.audioInit
    } catch (error) {
      this.audioInit = null
      throw error
    }
    this.flushPendingAudio()
  }

  private async initializeAudio(): Promise<void> {
    if (this.audioContext) return
    if (typeof AudioContext === 'undefined') {
      const message = 'Web Audio API не поддерживается этим браузером'
      this.reportUnsupported(message)
      throw new Error(message)
    }

    let context: AudioContext
    try {
      context = new AudioContext({ sampleRate: SAMPLE_RATE, latencyHint: 'interactive' })
    } catch (error) {
      const message = `Не удалось создать AudioContext: ${errorMessage(error)}`
      this.callbacks.onNetworkState('error', message)
      this.reportError(message, 'audio-context')
      throw new Error(message)
    }
    this.audioContext = context
    this.audioStats.outputLatencyMs = Math.round((context.outputLatency || context.baseLatency || 0) * 1000)

    this.mixedDestination = context.createMediaStreamDestination()
    this.inputDestination = context.createMediaStreamDestination()
    this.mixedBus = context.createGain()
    this.monitorGain = context.createGain()
    this.micGain = context.createGain()
    this.loopGain = context.createGain()
    this.analyser = context.createAnalyser()
    this.analyser.fftSize = 512
    this.levelData = new Float32Array(this.analyser.fftSize)

    this.mixedBus.connect(this.mixedDestination)
    this.mixedBus.connect(this.analyser)
    this.monitorGain.connect(context.destination)
    this.micGain.connect(this.mixedBus)
    this.micGain.connect(this.inputDestination)
    this.loopGain.connect(this.mixedBus)
    this.loopGain.connect(this.monitorGain)
    this.micGain.gain.value = this.microphoneMuted ? 0 : this.microphoneVolume

    for (let index = 0; index < PAD_COUNT; index += 1) {
      const gain = context.createGain()
      gain.gain.value = this.padVolumes[index]
      gain.connect(this.mixedBus)
      gain.connect(this.monitorGain)
      this.padGains[index] = gain
    }

    this.startLevelMeter()
    try {
      await context.resume()
    } catch (error) {
      this.reportError(`AudioContext ожидает действия пользователя: ${errorMessage(error)}`, 'audio-resume')
    }

    if (context.sampleRate !== SAMPLE_RATE) {
      this.reportUnsupported(`Браузер не предоставил AudioContext 48 kHz (фактически ${context.sampleRate} Hz)`)
      return
    }
    await this.initializeNetworkEncoder()
  }

  private async initializeNetworkEncoder(): Promise<void> {
    if (this.encoder || this.closed || !this.mixedDestination) return
    if (typeof AudioEncoder === 'undefined' || typeof MediaStreamTrackProcessor === 'undefined') {
      this.reportUnsupported('WebCodecs AudioEncoder или MediaStreamTrackProcessor недоступен')
      return
    }
    const track = this.mixedDestination.stream.getAudioTracks()[0]
    if (!track) {
      this.reportUnsupported('Не удалось получить дорожку смешанного звука')
      return
    }

    const config: AudioEncoderConfig = {
      codec: 'opus',
      sampleRate: SAMPLE_RATE,
      numberOfChannels: CHANNELS,
      bitrate: 64000,
    }
    try {
      const support = await AudioEncoder.isConfigSupported(config)
      if (!support.supported) {
        this.reportUnsupported('Raw Opus 48 kHz stereo не поддерживается AudioEncoder')
        return
      }
      if (this.closed) return
      const encoder = new AudioEncoder({
        output: (chunk) => this.handleEncodedAudio(chunk),
        error: (error) => {
          this.reportError(`Ошибка AudioEncoder: ${error.message}`, 'encoder-runtime')
          this.callbacks.onNetworkState('error', error.message)
        },
      })
      encoder.configure(support.config ?? config)
      this.encoder = encoder
      this.trackProcessor = new MediaStreamTrackProcessor({ track })
      const reader = this.trackProcessor.readable.getReader()
      this.captureReader = reader
      void this.captureAudio(reader)
    } catch (error) {
      const message = `Не удалось запустить сетевой Opus: ${errorMessage(error)}`
      this.reportUnsupported(message)
    }
  }

  private async captureAudio(reader: ReadableStreamDefaultReader<AudioData>): Promise<void> {
    try {
      while (!this.closed) {
        const result = await reader.read()
        if (result.done) break
        const data = result.value
        try {
          this.consumeCaptureData(data)
        } finally {
          data.close()
        }
      }
    } catch (error) {
      if (!this.closed) {
        this.reportError(`Захват смешанного звука остановлен: ${errorMessage(error)}`, 'capture')
      }
    }
  }

  private consumeCaptureData(data: AudioData): void {
    if (data.sampleRate !== SAMPLE_RATE) {
      this.reportUnsupported(`Дорожка захвата имеет ${data.sampleRate} Hz вместо 48000 Hz`)
      return
    }
    const frames = data.numberOfFrames
    if (frames <= 0 || data.numberOfChannels <= 0) return
    const left = new Float32Array(frames)
    const right = new Float32Array(frames)
    copyAudioChannel(data, 0, left)
    if (data.numberOfChannels > 1) copyAudioChannel(data, 1, right)
    else right.set(left)

    let offset = 0
    while (offset < frames) {
      const count = Math.min(FRAMES_PER_CHUNK - this.captureFill, frames - offset)
      this.captureLeft.set(left.subarray(offset, offset + count), this.captureFill)
      this.captureRight.set(right.subarray(offset, offset + count), this.captureFill)
      this.captureFill += count
      offset += count
      if (this.captureFill === FRAMES_PER_CHUNK) {
        this.encodeCaptureChunk()
        this.captureFill = 0
      }
    }
  }

  private encodeCaptureChunk(): void {
    const encoder = this.encoder
    if (!encoder || encoder.state !== 'configured') return
    if (encoder.encodeQueueSize > 32) {
      this.recordAudioStat('captureDropped')
      this.reportError('AudioEncoder перегружен, аудиофрагмент пропущен', 'encoder-overload')
      return
    }
    const planar = new Float32Array(FRAMES_PER_CHUNK * CHANNELS)
    planar.set(this.captureLeft, 0)
    planar.set(this.captureRight, FRAMES_PER_CHUNK)
    const init = {
      format: 'f32-planar' as const,
      sampleRate: SAMPLE_RATE,
      numberOfFrames: FRAMES_PER_CHUNK,
      numberOfChannels: CHANNELS,
      timestamp: this.captureTimestamp,
      duration: CHUNK_DURATION,
      data: planar,
    }
    const data = new AudioData(init)
    this.captureTimestamp += CHUNK_DURATION
    try {
      encoder.encode(data)
    } catch (error) {
      this.reportError(`Ошибка кодирования Opus: ${errorMessage(error)}`, 'encode')
    } finally {
      data.close()
    }
  }

  private handleEncodedAudio(chunk: EncodedAudioChunk): void {
    if (this.closed) return
    const duration = chunk.duration
    if (
      duration === null
      || duration < CHUNK_DURATION
      || duration > MAX_OPUS_PACKET_DURATION
      || duration % CHUNK_DURATION !== 0
    ) {
      this.reportError(`Opus chunk имеет некорректную длительность ${String(duration)} мкс`, 'chunk-duration')
      return
    }
    if (chunk.byteLength > MAX_AUDIO_PAYLOAD) {
      this.reportError(`Opus пакет ${chunk.byteLength} байт превышает 1024 байта`, 'audio-size')
      return
    }
    const payload = new Uint8Array(chunk.byteLength)
    chunk.copyTo(payload)
    this.sendJam(JAM_AUDIO, payload)
  }

  async listAudioInputs(): Promise<MediaDeviceInfo[]> {
    if (!navigator.mediaDevices?.enumerateDevices) {
      throw new Error('Перечисление аудиоустройств не поддерживается браузером')
    }
    const devices = await navigator.mediaDevices.enumerateDevices()
    return devices.filter((device) => device.kind === 'audioinput')
  }

  async setAudioInput(deviceId: string, mode: AudioInputMode): Promise<void> {
    this.microphoneDeviceId = deviceId
    this.microphoneMode = mode
    if (this.microphoneStream) await this.startMicrophone(true)
  }

  async setMicrophoneEnabled(enabled: boolean): Promise<void> {
    if (!enabled) {
      this.microphoneOperation += 1
      this.stopMicrophone()
      return
    }
    await this.startMicrophone(false)
  }

  private async startMicrophone(restart: boolean): Promise<void> {
    await this.ensureAudio()
    if (this.microphoneStream && !restart) return

    const operation = ++this.microphoneOperation
    this.stopMicrophone()
    const audio: MediaTrackConstraints = {
      echoCancellation: this.microphoneMode === 'voice',
      noiseSuppression: this.microphoneMode === 'voice',
      autoGainControl: false,
      channelCount: { ideal: this.microphoneMode === 'music' ? 2 : 1 },
    }
    if (this.microphoneDeviceId) audio.deviceId = { exact: this.microphoneDeviceId }

    let stream: MediaStream
    try {
      stream = await navigator.mediaDevices.getUserMedia({ audio, video: false })
    } catch (error) {
      if (operation !== this.microphoneOperation || this.closed) return
      const message = `Не удалось включить аудиовход: ${errorMessage(error)}`
      this.reportError(message, 'microphone')
      throw new Error(message)
    }
    if (this.closed || operation !== this.microphoneOperation || !this.audioContext || !this.micGain) {
      stream.getTracks().forEach((track) => track.stop())
      return
    }
    this.microphoneStream = stream
    this.microphoneSource = this.audioContext.createMediaStreamSource(stream)
    this.microphoneSource.connect(this.micGain)
    this.updateLocalStream()
  }

  private stopMicrophone(): void {
    this.microphoneSource?.disconnect()
    this.microphoneSource = null
    this.microphoneStream?.getTracks().forEach((track) => track.stop())
    this.microphoneStream = null
    this.updateLocalStream()
  }

  setMuted(muted: boolean): void {
    this.microphoneMuted = muted
    if (this.micGain && this.audioContext) {
      this.micGain.gain.setTargetAtTime(
        muted ? 0 : this.microphoneVolume,
        this.audioContext.currentTime,
        0.01,
      )
    }
  }

  setGain(gain: number): void {
    this.microphoneVolume = Number.isFinite(gain) ? Math.max(0, Math.min(4, gain)) : 1
    if (this.micGain && this.audioContext && !this.microphoneMuted) {
      this.micGain.gain.setTargetAtTime(this.microphoneVolume, this.audioContext.currentTime, 0.01)
    }
  }

  async setCameraEnabled(enabled: boolean): Promise<void> {
    if (!enabled) {
      this.cameraGeneration += 1
      if (this.cameraTimer !== null) clearInterval(this.cameraTimer)
      this.cameraTimer = null
      this.cameraStream?.getTracks().forEach((track) => track.stop())
      this.cameraStream = null
      if (this.cameraVideo) {
        this.cameraVideo.pause()
        this.cameraVideo.srcObject = null
      }
      this.cameraVideo = null
      this.cameraCanvas = null
      this.cameraBusy = false
      this.cameraProfileIndex = 0
      this.updateLocalStream()
      return
    }
    if (this.cameraStream) return

    let stream: MediaStream
    try {
      stream = await navigator.mediaDevices.getUserMedia({
        video: {
          width: { ideal: 320 },
          height: { ideal: 240 },
          frameRate: { ideal: 10, max: 10 },
        },
        audio: false,
      })
    } catch (error) {
      const message = `Не удалось включить камеру: ${errorMessage(error)}`
      this.reportError(message, 'camera')
      throw new Error(message)
    }
    if (this.closed) {
      stream.getTracks().forEach((track) => track.stop())
      return
    }

    const generation = ++this.cameraGeneration
    const video = document.createElement('video')
    video.muted = true
    video.playsInline = true
    video.autoplay = true
    video.srcObject = stream
    const canvas = document.createElement('canvas')
    canvas.width = 320
    canvas.height = 240
    this.cameraStream = stream
    this.cameraVideo = video
    this.cameraCanvas = canvas
    try {
      if (video.readyState < 1) {
        await new Promise<void>((resolve, reject) => {
          video.onloadedmetadata = () => resolve()
          video.onerror = () => reject(new Error('Не удалось загрузить видеопоток'))
        })
      }
      await video.play()
    } catch (error) {
      if (this.cameraStream === stream) await this.setCameraEnabled(false)
      else stream.getTracks().forEach((track) => track.stop())
      const message = `Не удалось запустить камеру: ${errorMessage(error)}`
      this.reportError(message, 'camera-start')
      throw new Error(message)
    }
    if (this.closed || generation !== this.cameraGeneration) {
      stream.getTracks().forEach((track) => track.stop())
      return
    }
    this.cameraProfileIndex = 0
    this.updateLocalStream()
    void this.captureCameraFrame(generation)
    this.cameraTimer = setInterval(() => void this.captureCameraFrame(generation), 100)
  }

  private async captureCameraFrame(generation: number): Promise<void> {
    if (this.cameraBusy || this.closed || generation !== this.cameraGeneration) return
    const video = this.cameraVideo
    const canvas = this.cameraCanvas
    if (!video || !canvas || video.readyState < 2) return
    const context = canvas.getContext('2d')
    if (!context) return
    this.cameraBusy = true
    try {
      let encoded = false
      for (let index = this.cameraProfileIndex; index < VIDEO_PROFILES.length; index += 1) {
        const profile = VIDEO_PROFILES[index]
        if (canvas.width !== profile.width || canvas.height !== profile.height) {
          canvas.width = profile.width
          canvas.height = profile.height
        }
        context.drawImage(video, 0, 0, profile.width, profile.height)
        const blob = await canvasJpeg(canvas, profile.quality)
        if (!blob || blob.size > MAX_VIDEO_PAYLOAD) continue
        if (this.closed || generation !== this.cameraGeneration) return

        const payload = new Uint8Array(await blob.arrayBuffer())
        if (payload.byteLength === 0 || payload.byteLength > MAX_VIDEO_PAYLOAD) continue
        this.cameraProfileIndex = index
        this.videoStats.lastBytes = payload.byteLength
        this.videoStats.maxBytes = Math.max(this.videoStats.maxBytes, payload.byteLength)
        this.videoStats.width = profile.width
        this.videoStats.height = profile.height
        this.videoStats.quality = profile.quality
        this.sendJam(JAM_VIDEO, payload)
        encoded = true
        break
      }
      if (!encoded && !this.closed && generation === this.cameraGeneration) {
        // A 24×18 low-quality JPEG normally fits even for noise. If an unusual
        // encoder still cannot fit, drop quietly and expose the rare failure.
        this.recordVideoStat('skipped')
        this.recordVideoStat('encodeFailures')
      }
    } catch (error) {
      this.recordVideoStat('skipped')
      this.recordVideoStat('encodeFailures')
      this.reportError(`Ошибка кодирования видеокадра: ${errorMessage(error)}`, 'video-frame')
    } finally {
      this.cameraBusy = false
    }
  }

  async loadPad(index: number, source: File | string): Promise<string> {
    this.assertPadIndex(index)
    await this.ensureAudio()
    const context = this.audioContext
    if (!context) throw new Error('AudioContext недоступен')
    let encoded: ArrayBuffer
    let label: string
    try {
      if (typeof source === 'string') {
        const response = await fetch(source)
        if (!response.ok) throw new Error(`HTTP ${response.status}`)
        encoded = await response.arrayBuffer()
        label = source
      } else {
        encoded = await source.arrayBuffer()
        label = source.name
      }
      const buffer = await context.decodeAudioData(encoded.slice(0))
      this.stopPad(index)
      this.padBuffers[index] = buffer
      return label
    } catch (error) {
      const message = `Не удалось загрузить пэд ${index + 1}: ${errorMessage(error)}`
      this.reportError(message, `pad-load-${index}`)
      throw new Error(message)
    }
  }

  triggerPad(index: number): void {
    this.assertPadIndex(index)
    const context = this.audioContext
    const buffer = this.padBuffers[index]
    const gain = this.padGains[index]
    if (!context || !buffer || !gain || this.closed) return
    if (context.state === 'suspended') {
      void context.resume().catch((error: unknown) => {
        this.reportError(`Не удалось возобновить звук: ${errorMessage(error)}`, 'audio-resume')
      })
    }
    this.stopPad(index)
    const source = context.createBufferSource()
    source.buffer = buffer
    source.connect(gain)
    source.onended = () => {
      if (this.padSources[index] === source) this.padSources[index] = null
      source.disconnect()
    }
    this.padSources[index] = source
    source.start()
  }

  setPadVolume(index: number, value: number): void {
    this.assertPadIndex(index)
    const volume = Number.isFinite(value) ? Math.max(0, Math.min(4, value)) : 1
    this.padVolumes[index] = volume
    const gain = this.padGains[index]
    if (gain && this.audioContext) {
      gain.gain.setTargetAtTime(volume, this.audioContext.currentTime, 0.01)
    }
  }

  startLoop(source: LoopSource): void {
    if (this.closed || this.loopStatus === 'recording') return
    const operation = ++this.loopOperation
    this.clearLoopTimers()
    this.stopLoopNode()
    this.loopBuffer = null
    this.loopOffset = 0
    this.loopPosition = 0
    this.loopSourceKind = source
    this.setLoopStatus('empty', 0)
    void this.beginLoopRecording(source, operation).catch((error: unknown) => {
      if (operation !== this.loopOperation || this.closed) return
      this.reportError(`Не удалось записать луп: ${errorMessage(error)}`, 'loop-record')
      this.clearLoopTimers()
      this.setLoopStatus('empty', 0)
    })
  }

  private async beginLoopRecording(source: LoopSource, operation: number): Promise<void> {
    await this.ensureAudio()
    if (this.closed || operation !== this.loopOperation) return
    if (typeof MediaRecorder === 'undefined') {
      this.reportError('MediaRecorder не поддерживается, запись лупа недоступна', 'loop-unsupported')
      this.setLoopStatus('empty', 0)
      return
    }
    const destination = source === 'input' ? this.inputDestination : this.mixedDestination
    if (!destination) throw new Error('Аудиошина для записи недоступна')

    const chunks: Blob[] = []
    const options: MediaRecorderOptions = {}
    const mimeTypes = ['audio/webm;codecs=opus', 'audio/webm', 'audio/ogg;codecs=opus']
    const mimeType = mimeTypes.find((value) => MediaRecorder.isTypeSupported(value))
    if (mimeType) options.mimeType = mimeType
    const recorder = new MediaRecorder(destination.stream, options)
    this.recorder = recorder
    this.recordingStartedAt = performance.now()
    recorder.ondataavailable = (event) => {
      if (event.data.size > 0) chunks.push(event.data)
    }
    recorder.onerror = () => {
      this.reportError('MediaRecorder сообщил об ошибке записи лупа', 'loop-recorder')
    }
    recorder.onstop = () => {
      void this.finishLoopRecording(recorder, chunks, operation)
    }
    recorder.start(250)
    this.setLoopStatus('recording', 0)
    this.startLoopTicker()
    this.recordingTimeout = setTimeout(() => {
      if (operation === this.loopOperation) this.stopLoop()
    }, MAX_LOOP_SECONDS * 1000)
  }

  stopLoop(): void {
    if (this.loopStatus !== 'recording') return
    this.loopPosition = Math.min(MAX_LOOP_SECONDS, (performance.now() - this.recordingStartedAt) / 1000)
    this.emitLoopState()
    if (this.recordingTimeout !== null) clearTimeout(this.recordingTimeout)
    this.recordingTimeout = null
    const recorder = this.recorder
    if (recorder && recorder.state !== 'inactive') {
      try {
        recorder.stop()
      } catch (error) {
        this.reportError(`Не удалось остановить запись лупа: ${errorMessage(error)}`, 'loop-stop')
      }
    }
  }

  private async finishLoopRecording(
    recorder: MediaRecorder,
    chunks: Blob[],
    operation: number,
  ): Promise<void> {
    if (this.recorder === recorder) this.recorder = null
    if (this.closed || operation !== this.loopOperation) return
    const context = this.audioContext
    if (!context || chunks.length === 0) {
      this.reportError('Луп не содержит аудиоданных', 'loop-empty')
      this.clearLoopTimers()
      this.setLoopStatus('empty', 0)
      return
    }
    try {
      const blob = new Blob(chunks, { type: recorder.mimeType || 'audio/webm' })
      const encoded = await blob.arrayBuffer()
      const buffer = await context.decodeAudioData(encoded)
      if (this.closed || operation !== this.loopOperation) return
      this.loopBuffer = buffer
      this.loopOffset = 0
      this.startLoopPlayback(0)
    } catch (error) {
      this.reportError(`Не удалось декодировать луп: ${errorMessage(error)}`, 'loop-decode')
      this.clearLoopTimers()
      this.setLoopStatus('empty', 0)
    }
  }

  toggleLoop(): void {
    if (this.loopStatus === 'recording') this.stopLoop()
    else if (this.loopStatus === 'playing') this.pauseLoop()
    else if (this.loopStatus === 'paused') this.resumeLoop()
    else this.startLoop(this.loopSourceKind)
  }

  clearLoop(): void {
    this.loopOperation += 1
    this.clearLoopTimers()
    const recorder = this.recorder
    this.recorder = null
    if (recorder) {
      recorder.ondataavailable = null
      recorder.onerror = null
      recorder.onstop = null
      if (recorder.state !== 'inactive') {
        try {
          recorder.stop()
        } catch {
          // The recorder may already be stopping.
        }
      }
    }
    this.stopLoopNode()
    this.loopBuffer = null
    this.loopOffset = 0
    this.setLoopStatus('empty', 0)
  }

  private pauseLoop(): void {
    if (!this.audioContext || !this.loopBuffer) return
    this.loopOffset = this.currentLoopPosition()
    this.stopLoopNode()
    this.clearLoopTicker()
    this.setLoopStatus('paused', this.loopOffset)
  }

  private resumeLoop(): void {
    if (!this.loopBuffer) return
    this.startLoopPlayback(this.loopOffset)
  }

  private startLoopPlayback(offset: number): void {
    const context = this.audioContext
    const buffer = this.loopBuffer
    const gain = this.loopGain
    if (!context || !buffer || !gain || this.closed) return
    this.stopLoopNode()
    if (context.state === 'suspended') {
      void context.resume().catch((error: unknown) => {
        this.reportError(`Не удалось возобновить луп: ${errorMessage(error)}`, 'loop-resume')
      })
    }
    const source = context.createBufferSource()
    source.buffer = buffer
    source.loop = true
    source.connect(gain)
    this.loopNode = source
    this.loopOffset = Math.max(0, Math.min(offset, buffer.duration))
    this.loopStartedAt = context.currentTime
    source.start(0, this.loopOffset)
    this.setLoopStatus('playing', this.loopOffset)
    this.startLoopTicker()
  }

  private currentLoopPosition(): number {
    const context = this.audioContext
    const buffer = this.loopBuffer
    if (!context || !buffer || buffer.duration <= 0) return 0
    return (this.loopOffset + context.currentTime - this.loopStartedAt) % buffer.duration
  }

  private stopLoopNode(): void {
    const source = this.loopNode
    this.loopNode = null
    if (source) {
      try {
        source.stop()
      } catch {
        // Already stopped.
      }
      source.disconnect()
    }
  }

  private setLoopStatus(status: LoopStatus, seconds: number): void {
    this.loopStatus = status
    this.loopPosition = Math.max(0, seconds)
    this.emitLoopState()
  }

  private emitLoopState(): void {
    this.callbacks.onLoopState({
      status: this.loopStatus,
      position: this.loopPosition,
      duration: this.loopBuffer?.duration ?? 0,
      source: this.loopSourceKind,
    })
  }

  private startLoopTicker(): void {
    if (this.loopTicker !== null) return
    this.loopTicker = setInterval(() => {
      if (this.loopStatus === 'recording') {
        this.loopPosition = Math.min(MAX_LOOP_SECONDS, (performance.now() - this.recordingStartedAt) / 1000)
        this.emitLoopState()
      } else if (this.loopStatus === 'playing') {
        this.loopPosition = this.currentLoopPosition()
        this.emitLoopState()
      }
    }, 200)
  }

  private clearLoopTicker(): void {
    if (this.loopTicker !== null) clearInterval(this.loopTicker)
    this.loopTicker = null
  }

  private clearLoopTimers(): void {
    if (this.recordingTimeout !== null) clearTimeout(this.recordingTimeout)
    this.recordingTimeout = null
    this.clearLoopTicker()
  }

  private handleArrayBuffer(buffer: ArrayBuffer): void {
    const packet = parseJamPacket(buffer)
    if (!packet || !this.roomUuid || !this.userUuid) return
    const bytes = new Uint8Array(buffer)
    if (!sameBytes(bytes.subarray(5, 21), this.roomUuid)) return
    if (sameBytes(bytes.subarray(21, 37), this.userUuid)) return
    if (packet.kind === JAM_AUDIO) {
      if (packet.payload.byteLength === 0 || packet.payload.byteLength > MAX_AUDIO_PAYLOAD) return
      this.recordAudioStat('received')
      if (!this.audioContext) {
        if (this.pendingAudio.length >= MAX_PENDING_AUDIO_PACKETS) {
          this.pendingAudio.shift()
          this.recordAudioStat('pendingDropped')
        }
        this.pendingAudio.push({
          userId: packet.userId,
          payload: packet.payload.slice(),
          timestamp: packet.timestamp,
        })
        void this.ensureAudio().catch(() => undefined)
      } else {
        this.decodeAudioPacket(packet.userId, packet.payload, packet.timestamp)
      }
    } else {
      if (packet.payload.byteLength === 0 || packet.payload.byteLength > MAX_VIDEO_PAYLOAD) return
      this.showRemoteVideo(packet.userId, packet.payload)
    }
  }

  private flushPendingAudio(): void {
    if (!this.audioContext || this.pendingAudio.length === 0) return
    const packets = this.pendingAudio.splice(0)
    for (const packet of packets) {
      this.decodeAudioPacket(packet.userId, packet.payload, packet.timestamp)
    }
  }

  private decodeAudioPacket(userId: string, payload: Uint8Array, timestamp: bigint): void {
    const context = this.audioContext
    if (!context || this.closed) return
    if (typeof AudioDecoder === 'undefined') {
      this.reportUnsupported('WebCodecs AudioDecoder недоступен')
      return
    }
    const peer = this.getRemotePeer(userId)
    if (!peer.gain) {
      peer.gain = context.createGain()
      peer.gain.connect(context.destination)
    }
    if (!peer.decoder) {
      try {
        const decoder = new AudioDecoder({
          output: (data) => this.handleDecodedAudio(peer, data),
          error: (error) => {
            peer.decoder = null
            this.reportError(`Аудиодекодер ${userId}: ${error.message}`, `decoder-${userId}`)
          },
        })
        decoder.configure({ codec: 'opus', sampleRate: SAMPLE_RATE, numberOfChannels: CHANNELS })
        peer.decoder = decoder
      } catch (error) {
        this.reportError(`Не удалось создать AudioDecoder: ${errorMessage(error)}`, `decoder-create-${userId}`)
        return
      }
    }
    const decoder = peer.decoder
    if (decoder.state !== 'configured') return
    if (decoder.decodeQueueSize > 24) {
      this.recordAudioStat('decodeDropped')
      this.reportError(`Аудиодекодер ${userId} перегружен`, `decoder-queue-${userId}`)
      return
    }
    try {
      const chunk = new EncodedAudioChunk({
        type: 'key',
        timestamp: Number(timestamp * 1000n),
        data: payload,
      })
      decoder.decode(chunk)
    } catch (error) {
      this.reportError(`Ошибка декодирования Opus: ${errorMessage(error)}`, `decode-${userId}`)
    }
  }

  private handleDecodedAudio(peer: RemotePeer, data: AudioData): void {
    const context = this.audioContext
    try {
      if (!context || this.closed || !peer.gain) return
      const buffer = context.createBuffer(data.numberOfChannels, data.numberOfFrames, data.sampleRate)
      for (let channel = 0; channel < data.numberOfChannels; channel += 1) {
        copyAudioChannel(data, channel, buffer.getChannelData(channel))
      }
      const now = context.currentTime
      const hadSchedule = peer.nextPlayTime > 0
      if (peer.nextPlayTime < now + MIN_PLAYBACK_AHEAD || peer.nextPlayTime > now + MAX_PLAYBACK_AHEAD) {
        // Never schedule a new timeline on top of old future buffers: that used
        // to produce audible doubling after a late decoder/network burst.
        for (const [source, startTime] of peer.scheduledSources) {
          if (startTime <= now) continue
          source.onended = null
          try {
            source.stop()
          } catch {
            // Already stopped.
          }
          source.disconnect()
          peer.scheduledSources.delete(source)
        }
        peer.nextPlayTime = now + PLAYBACK_DELAY
        if (hadSchedule) this.recordAudioStat('playbackResets')
      }
      const source = context.createBufferSource()
      source.buffer = buffer
      source.connect(peer.gain)
      source.onended = () => {
        peer.scheduledSources.delete(source)
        source.disconnect()
      }
      source.start(peer.nextPlayTime)
      peer.scheduledSources.set(source, peer.nextPlayTime)
      this.audioStats.jitterBufferMs = Math.round(Math.max(0, peer.nextPlayTime - now) * 1000)
      this.audioStats.outputLatencyMs = Math.round((context.outputLatency || context.baseLatency || 0) * 1000)
      peer.nextPlayTime += buffer.duration
      this.recordAudioStat('decodedScheduled')
      if (context.state === 'suspended') {
        void context.resume().catch(() => undefined)
      }
    } catch (error) {
      this.reportError(`Не удалось воспроизвести удалённый звук: ${errorMessage(error)}`, `playback-${peer.userId}`)
    } finally {
      data.close()
    }
  }

  private showRemoteVideo(userId: string, payload: Uint8Array): void {
    try {
      const peer = this.getRemotePeer(userId)
      const bytes = payload.slice()
      const blob = new Blob([bytes], { type: 'image/jpeg' })
      const url = URL.createObjectURL(blob)
      if (peer.videoUrl) URL.revokeObjectURL(peer.videoUrl)
      peer.videoUrl = url
      this.recordVideoStat('received')
      this.callbacks.onRemoteFrame(userId, url)
    } catch (error) {
      this.reportError(`Не удалось показать видеокадр: ${errorMessage(error)}`, `video-${userId}`)
    }
  }

  private getRemotePeer(userId: string): RemotePeer {
    let peer = this.remotes.get(userId)
    if (!peer) {
      peer = { userId, decoder: null, gain: null, nextPlayTime: 0, scheduledSources: new Map(), videoUrl: null }
      this.remotes.set(userId, peer)
    }
    return peer
  }

  private sendJam(kind: number, payload: Uint8Array): boolean {
    const socket = this.ws
    const roomUuid = this.roomUuid
    const userUuid = this.userUuid
    const payloadLimit = kind === JAM_VIDEO ? MAX_VIDEO_PAYLOAD : MAX_AUDIO_PAYLOAD
    if (payload.byteLength === 0 || payload.byteLength > payloadLimit) return false
    if (!socket || socket.readyState !== WebSocket.OPEN || !roomUuid || !userUuid || this.closed) {
      this.recordSocketDrop(kind)
      return false
    }
    if (socket.bufferedAmount > MAX_SOCKET_BUFFERED_BYTES) {
      // WebSocket has no packet TTL. Drop new real-time media instead of
      // queueing seconds of stale audio/video behind a slow connection.
      this.recordSocketDrop(kind)
      return false
    }
    const buffer = new ArrayBuffer(JAM_HEADER_SIZE + payload.byteLength)
    const bytes = new Uint8Array(buffer)
    bytes.set(JAM_MAGIC, 0)
    bytes[4] = kind
    bytes.set(roomUuid, 5)
    bytes.set(userUuid, 21)
    const view = new DataView(buffer)
    this.sequence = (this.sequence + 1) >>> 0
    view.setUint32(37, this.sequence, false)
    view.setBigUint64(41, BigInt(Date.now()), false)
    bytes.set(payload, JAM_HEADER_SIZE)
    try {
      socket.send(bytes)
      if (kind === JAM_AUDIO) this.recordAudioStat('sent')
      else {
        this.recordVideoStat('sent')
        this.publishVideoStats()
      }
      return true
    } catch (error) {
      this.recordSocketDrop(kind)
      this.reportError(`Не удалось отправить медиапакет: ${errorMessage(error)}`, 'socket-send')
      return false
    }
  }

  private recordSocketDrop(kind: number): void {
    if (kind === JAM_AUDIO) this.recordAudioStat('socketDropped')
    else if (kind === JAM_VIDEO) {
      this.recordVideoStat('skipped')
      this.publishVideoStats()
    }
  }

  private recordAudioStat(key: keyof AudioNetworkStats): void {
    if (this.closed) return
    this.audioStats[key] += 1
    if (this.audioStatsTimer !== null) return
    const elapsed = Date.now() - this.lastAudioStatsEmit
    if (elapsed >= AUDIO_STATS_INTERVAL) {
      this.publishAudioStats()
      return
    }
    this.audioStatsTimer = setTimeout(() => {
      this.audioStatsTimer = null
      this.publishAudioStats()
    }, AUDIO_STATS_INTERVAL - elapsed)
  }

  private publishAudioStats(): void {
    if (this.closed) return
    this.lastAudioStatsEmit = Date.now()
    this.callbacks.onAudioStats({ ...this.audioStats })
  }

  private recordVideoStat(key: 'sent' | 'received' | 'skipped' | 'encodeFailures'): void {
    if (this.closed) return
    this.videoStats[key] += 1
    this.publishVideoStats()
  }

  private publishVideoStats(): void {
    if (!this.closed) this.callbacks.onVideoStats({ ...this.videoStats })
  }

  private resetVideoStats(): void {
    Object.assign(this.videoStats, {
      sent: 0,
      received: 0,
      skipped: 0,
      encodeFailures: 0,
      lastBytes: 0,
      maxBytes: 0,
      width: 0,
      height: 0,
      quality: 0,
    })
    this.publishVideoStats()
  }

  private resetAudioStats(): void {
    if (this.audioStatsTimer !== null) clearTimeout(this.audioStatsTimer)
    this.audioStatsTimer = null
    Object.assign(this.audioStats, {
      sent: 0,
      received: 0,
      decodedScheduled: 0,
      captureDropped: 0,
      decodeDropped: 0,
      pendingDropped: 0,
      playbackResets: 0,
      socketDropped: 0,
      jitterBufferMs: 0,
      outputLatencyMs: 0,
    })
    this.lastAudioStatsEmit = 0
    this.callbacks.onAudioStats({ ...this.audioStats })
  }

  private startLevelMeter(): void {
    if (this.levelFrame !== null) return
    const tick = (time: number) => {
      if (this.closed) return
      if (this.analyser && this.levelData && time - this.lastLevelTime >= 50) {
        this.lastLevelTime = time
        this.analyser.getFloatTimeDomainData(this.levelData)
        let sum = 0
        for (const sample of this.levelData) sum += sample * sample
        const rms = Math.sqrt(sum / this.levelData.length)
        this.callbacks.onAudioLevel(Math.min(1, rms * 4))
      }
      this.levelFrame = requestAnimationFrame(tick)
    }
    this.levelFrame = requestAnimationFrame(tick)
  }

  private updateLocalStream(): void {
    if (this.closed) return
    const tracks: MediaStreamTrack[] = []
    if (this.microphoneStream) tracks.push(...this.microphoneStream.getAudioTracks())
    if (this.cameraStream) tracks.push(...this.cameraStream.getVideoTracks())
    this.callbacks.onLocalStream(tracks.length > 0 ? new MediaStream(tracks) : null)
  }

  private stopPad(index: number): void {
    const source = this.padSources[index]
    this.padSources[index] = null
    if (source) {
      source.onended = null
      try {
        source.stop()
      } catch {
        // Already stopped.
      }
      source.disconnect()
    }
  }

  private assertPadIndex(index: number): void {
    if (!Number.isInteger(index) || index < 0 || index >= PAD_COUNT) {
      throw new Error(`Индекс пэда должен быть от 0 до ${PAD_COUNT - 1}`)
    }
  }

  private reportError(message: string, key: string): void {
    const now = Date.now()
    const previous = this.errorTimes.get(key) ?? 0
    if (now - previous < 5000) return
    this.errorTimes.set(key, now)
    this.callbacks.onError(message)
  }

  private reportUnsupported(detail: string): void {
    if (this.unsupportedDetails.has(detail)) return
    this.unsupportedDetails.add(detail)
    this.callbacks.onNetworkState('unsupported', detail)
    this.callbacks.onError(detail)
  }

  private disconnectSocket(): void {
    const socket = this.ws
    this.ws = null
    if (socket) {
      socket.onopen = null
      socket.onmessage = null
      socket.onerror = null
      socket.onclose = null
      try {
        socket.close()
      } catch {
        // Already closed.
      }
    }
  }

  private clearRemotes(): void {
    for (const peer of this.remotes.values()) {
      if (peer.decoder && peer.decoder.state !== 'closed') {
        try {
          peer.decoder.close()
        } catch {
          // Already closed.
        }
      }
      for (const source of peer.scheduledSources.keys()) {
        source.onended = null
        try {
          source.stop()
        } catch {
          // Already stopped.
        }
        source.disconnect()
      }
      peer.scheduledSources.clear()
      peer.gain?.disconnect()
      if (peer.videoUrl) {
        URL.revokeObjectURL(peer.videoUrl)
        this.callbacks.onRemoteFrameRemove(peer.userId)
      }
    }
    this.remotes.clear()
    this.pendingAudio.length = 0
  }

  close(): void {
    if (this.closed) return
    this.closed = true
    if (this.audioStatsTimer !== null) clearTimeout(this.audioStatsTimer)
    this.audioStatsTimer = null
    this.cameraGeneration += 1
    this.microphoneOperation += 1
    this.loopOperation += 1
    this.disconnectSocket()
    this.clearRemotes()

    if (this.cameraTimer !== null) clearInterval(this.cameraTimer)
    this.cameraTimer = null
    this.cameraStream?.getTracks().forEach((track) => track.stop())
    this.cameraStream = null
    if (this.cameraVideo) {
      this.cameraVideo.pause()
      this.cameraVideo.srcObject = null
    }
    this.cameraVideo = null
    this.cameraCanvas = null

    this.microphoneSource?.disconnect()
    this.microphoneSource = null
    this.microphoneStream?.getTracks().forEach((track) => track.stop())
    this.microphoneStream = null

    this.clearLoopTimers()
    if (this.recorder) {
      this.recorder.ondataavailable = null
      this.recorder.onerror = null
      this.recorder.onstop = null
      if (this.recorder.state !== 'inactive') {
        try {
          this.recorder.stop()
        } catch {
          // Already stopping.
        }
      }
      this.recorder = null
    }
    this.stopLoopNode()
    for (let index = 0; index < PAD_COUNT; index += 1) this.stopPad(index)

    if (this.captureReader) void this.captureReader.cancel().catch(() => undefined)
    this.captureReader = null
    this.trackProcessor = null
    if (this.encoder && this.encoder.state !== 'closed') {
      try {
        this.encoder.close()
      } catch {
        // Already closed.
      }
    }
    this.encoder = null

    if (this.levelFrame !== null) cancelAnimationFrame(this.levelFrame)
    this.levelFrame = null
    const context = this.audioContext
    this.audioContext = null
    if (context && context.state !== 'closed') void context.close().catch(() => undefined)

    this.callbacks.onLocalStream(null)
    this.callbacks.onAudioLevel(0)
    this.callbacks.onNetworkState('disconnected')
    this.loopStatus = 'empty'
    this.loopPosition = 0
    this.emitLoopState()
  }
}
