import { useCallback, useEffect, useRef, useState } from 'react'
import type { FormEvent } from 'react'
import { Camera, CameraOff, Check, Circle, Copy, Disc3, Download, LogOut, MessageSquare, Mic, MicOff, Music2, Pause, Play, Radio, Send, Square, Trash2, Upload, UserPlus, Users, Volume2 } from 'lucide-react'
import { AccountHeader } from '@/components/AccountHeader'
import { inviteToRoom, isRoomOwner, publicRoomUrl, roomSocketUrl, type Participant, type RoomInfo, type Session } from '@/lib/api'
import { StudioMedia, type AudioInputMode, type AudioNetworkStats, type LoopState, type VideoNetworkStats } from '@/lib/media'

interface StudioScreenProps {
  session: Session
  room: RoomInfo
  onLeave: () => void
  onHome: () => void
  onProfile: () => void
  onLogout: () => void
}

interface ChatMessage {
  id: string
  from: string
  fromName: string
  text: string
  at: number
}

interface Pad {
  name: string
  source?: string
  volume: number
}

type ServerMessage =
  | { type: 'welcome'; room: RoomInfo; you: Participant; media_port: number }
  | { type: 'participant_joined'; participant: Participant }
  | { type: 'participant_left'; user_id: string }
  | { type: 'participants'; list: Participant[] }
  | { type: 'chat'; from: string; from_name: string; text: string; at: number }
  | { type: 'participant_state'; user_id: string; muted: boolean }
  | { type: 'error'; message: string }

const initialPads: Pad[] = [
  { name: 'Kick', source: 'samples/kick.wav', volume: 0.8 },
  { name: 'Snare', source: 'samples/snare.wav', volume: 0.8 },
  { name: 'Hi-hat', source: 'samples/hat.wav', volume: 0.65 },
  { name: 'Clap', source: 'samples/clap.wav', volume: 0.75 },
  ...Array.from({ length: 4 }, () => ({ name: '', volume: 0.8 })),
]

const initialAudioStats: AudioNetworkStats = {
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

const initialVideoStats: VideoNetworkStats = {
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

const AUDIO_DEVICE_KEY = 'fork-jam-audio-device'
const AUDIO_MODE_KEY = 'fork-jam-audio-mode'

export function StudioScreen({ session, room: initialRoom, onLeave, onHome, onProfile, onLogout }: StudioScreenProps) {
  const [room, setRoom] = useState(initialRoom)
  const [participants, setParticipants] = useState<Participant[]>([])
  const [selfId, setSelfId] = useState('')
  const [messages, setMessages] = useState<ChatMessage[]>([])
  const [chatInput, setChatInput] = useState('')
  const [connection, setConnection] = useState<'connecting' | 'online' | 'closed'>('connecting')
  const [network, setNetwork] = useState('Медиаканал ещё не подключён')
  const [error, setError] = useState('')
  const [mediaReady, setMediaReady] = useState(false)
  const [mediaBusy, setMediaBusy] = useState<'microphone' | 'camera' | null>(null)
  const [micEnabled, setMicEnabled] = useState(false)
  const [cameraEnabled, setCameraEnabled] = useState(false)
  const [gain, setGain] = useState(1)
  const [level, setLevel] = useState(0)
  const [localStream, setLocalStream] = useState<MediaStream | null>(null)
  const [frames, setFrames] = useState<Record<string, string>>({})
  const [remoteFrameCounts, setRemoteFrameCounts] = useState<Record<string, number>>({})
  const [audioInputs, setAudioInputs] = useState<MediaDeviceInfo[]>([])
  const [audioDeviceId, setAudioDeviceId] = useState(() => localStorage.getItem(AUDIO_DEVICE_KEY) ?? '')
  const [audioInputMode, setAudioInputMode] = useState<AudioInputMode>(() => localStorage.getItem(AUDIO_MODE_KEY) === 'music' ? 'music' : 'voice')
  const [pads, setPads] = useState(initialPads)
  const [activePad, setActivePad] = useState<number | null>(null)
  const [audioStats, setAudioStats] = useState<AudioNetworkStats>(initialAudioStats)
  const [videoStats, setVideoStats] = useState<VideoNetworkStats>(initialVideoStats)
  const [loop, setLoop] = useState<LoopState>({ status: 'empty', position: 0, duration: 0, source: 'input' })
  const [loopSource, setLoopSource] = useState<'input' | 'bus'>('input')
  const [copyStatus, setCopyStatus] = useState('')
  const [inviteNickname, setInviteNickname] = useState('')
  const [inviting, setInviting] = useState(false)
  const [inviteStatus, setInviteStatus] = useState<{ kind: 'success' | 'error'; text: string } | null>(null)

  const wsRef = useRef<WebSocket | null>(null)
  const mediaRef = useRef<StudioMedia | null>(null)
  const localVideoRef = useRef<HTMLVideoElement | null>(null)
  const chatEndRef = useRef<HTMLDivElement | null>(null)
  const fileInputs = useRef<Array<HTMLInputElement | null>>([])
  const loadedPads = useRef(new Set<number>())
  const padTimer = useRef<ReturnType<typeof setTimeout> | null>(null)

  const refreshAudioInputs = useCallback(async () => {
    const media = mediaRef.current
    if (!media) return
    try {
      const devices = await media.listAudioInputs()
      if (mediaRef.current === media) setAudioInputs(devices)
    } catch (reason) {
      if (mediaRef.current === media) {
        setError(reason instanceof Error ? reason.message : 'Не удалось получить список аудиовходов')
      }
    }
  }, [])

  useEffect(() => {
    if (!mediaReady) return
    void refreshAudioInputs()
    const devices = navigator.mediaDevices
    if (!devices) return
    const handleDeviceChange = () => void refreshAudioInputs()
    devices.addEventListener('devicechange', handleDeviceChange)
    return () => devices.removeEventListener('devicechange', handleDeviceChange)
  }, [mediaReady, refreshAudioInputs])

  useEffect(() => {
    if (localVideoRef.current) localVideoRef.current.srcObject = localStream
  }, [localStream])

  useEffect(() => {
    chatEndRef.current?.scrollIntoView({ block: 'nearest' })
  }, [messages])

  useEffect(() => {
    let disposed = false
    const ws = new WebSocket(roomSocketUrl(initialRoom.id, session.token))
    wsRef.current = ws

    ws.onopen = () => setConnection('connecting')
    ws.onmessage = (event) => {
      let message: ServerMessage
      try { message = JSON.parse(String(event.data)) } catch { return }
      if (message.type === 'welcome') {
        setSelfId(message.you.user_id)
        setRoom(message.room)
        setParticipants((current) => current.some((p) => p.user_id === message.you.user_id) ? current : [...current, message.you])
        setConnection('online')
        setError('')
        const media = new StudioMedia({
          onRemoteFrame: (userId, url) => {
            setFrames((current) => ({ ...current, [userId]: url }))
            setRemoteFrameCounts((current) => ({ ...current, [userId]: (current[userId] ?? 0) + 1 }))
          },
          onRemoteFrameRemove: (userId) => {
            setFrames((current) => {
              const next = { ...current }
              delete next[userId]
              return next
            })
            setRemoteFrameCounts((current) => {
              const next = { ...current }
              delete next[userId]
              return next
            })
          },
          onLocalStream: setLocalStream,
          onError: (message) => setError(message),
          onNetworkState: (state, detail) => setNetwork(detail || (state === 'connected' ? 'Медиаканал подключён' : state === 'unsupported' ? 'WebCodecs не поддерживается' : 'Медиаканал отключён')),
          onAudioLevel: setLevel,
          onAudioStats: setAudioStats,
          onVideoStats: setVideoStats,
          onLoopState: setLoop,
        })
        mediaRef.current = media
        setMediaReady(false)
        void media.connect(message.room.id, message.you.user_id, session.token).then(() => {
          if (!disposed && mediaRef.current === media) setMediaReady(true)
        }).catch((reason) => {
          if (!disposed) setError(reason instanceof Error ? reason.message : 'Не удалось подключить медиаканал')
        })
      } else if (message.type === 'participants') {
        setParticipants(message.list)
      } else if (message.type === 'participant_joined') {
        setParticipants((current) => [...current.filter((p) => p.user_id !== message.participant.user_id), message.participant])
      } else if (message.type === 'participant_left') {
        setParticipants((current) => current.filter((p) => p.user_id !== message.user_id))
        setFrames((current) => {
          const next = { ...current }
          delete next[message.user_id]
          return next
        })
        setRemoteFrameCounts((current) => {
          const next = { ...current }
          delete next[message.user_id]
          return next
        })
      } else if (message.type === 'participant_state') {
        setParticipants((current) => current.map((p) => p.user_id === message.user_id ? { ...p, muted: message.muted } : p))
      } else if (message.type === 'chat') {
        setMessages((current) => [...current.slice(-499), {
          id: `${message.at}-${message.from}-${current.length}`,
          from: message.from,
          fromName: message.from_name,
          text: message.text,
          at: message.at,
        }])
      } else if (message.type === 'error') {
        setError(message.message)
      }
    }
    ws.onerror = () => setError('Ошибка управляющего WebSocket')
    ws.onclose = () => {
      if (!disposed) {
        setConnection('closed')
        setMediaReady(false)
      }
      mediaRef.current?.close()
      mediaRef.current = null
    }

    return () => {
      disposed = true
      if (ws.readyState === WebSocket.OPEN) ws.send(JSON.stringify({ type: 'leave' }))
      ws.close()
      mediaRef.current?.close()
      mediaRef.current = null
      if (padTimer.current) clearTimeout(padTimer.current)
    }
  }, [initialRoom.id, session.token])

  function sendControl(message: object) {
    if (wsRef.current?.readyState === WebSocket.OPEN) wsRef.current.send(JSON.stringify(message))
  }

  async function toggleMicrophone() {
    const media = mediaRef.current
    if (!mediaReady || !media || mediaBusy) return
    setMediaBusy('microphone')
    try {
      const next = !micEnabled
      if (next) await media.setAudioInput(audioDeviceId, audioInputMode)
      await media.setMicrophoneEnabled(next)
      setMicEnabled(next)
      media.setMuted(!next)
      sendControl({ type: 'set_muted', muted: !next })
      if (next) await refreshAudioInputs()
      setError('')
    } catch (reason) {
      setError(reason instanceof Error ? reason.message : 'Микрофон недоступен')
    } finally {
      setMediaBusy(null)
    }
  }

  async function changeAudioInput(deviceId: string, mode: AudioInputMode) {
    setAudioDeviceId(deviceId)
    setAudioInputMode(mode)
    localStorage.setItem(AUDIO_DEVICE_KEY, deviceId)
    localStorage.setItem(AUDIO_MODE_KEY, mode)
    const media = mediaRef.current
    if (!media || !micEnabled || mediaBusy) return

    setMediaBusy('microphone')
    try {
      await media.setAudioInput(deviceId, mode)
      await refreshAudioInputs()
      setError('')
    } catch (reason) {
      setMicEnabled(false)
      media.setMuted(true)
      sendControl({ type: 'set_muted', muted: true })
      setError(reason instanceof Error ? reason.message : 'Не удалось сменить аудиовход')
    } finally {
      setMediaBusy(null)
    }
  }

  async function toggleCamera() {
    const media = mediaRef.current
    if (!mediaReady || !media || mediaBusy) return
    setMediaBusy('camera')
    try {
      const next = !cameraEnabled
      await media.setCameraEnabled(next)
      setCameraEnabled(next)
      setError('')
    } catch (reason) {
      setError(reason instanceof Error ? reason.message : 'Камера недоступна')
    } finally {
      setMediaBusy(null)
    }
  }

  async function preparePad(index: number) {
    const media = mediaRef.current
    if (!media) throw new Error('Медиадвижок ещё подключается')
    await media.ensureAudio()
    const pad = pads[index]
    if (pad.source && !loadedPads.current.has(index)) {
      await media.loadPad(index, `${import.meta.env.BASE_URL}${pad.source}`)
      loadedPads.current.add(index)
    }
  }

  async function triggerPad(index: number) {
    try {
      if (!pads[index].source) {
        fileInputs.current[index]?.click()
        return
      }
      await preparePad(index)
      mediaRef.current?.triggerPad(index)
      setActivePad(index)
      if (padTimer.current) clearTimeout(padTimer.current)
      padTimer.current = setTimeout(() => setActivePad(null), 140)
      setError('')
    } catch (reason) {
      setError(reason instanceof Error ? reason.message : 'Не удалось воспроизвести сэмпл')
    }
  }

  async function uploadPad(index: number, file?: File) {
    if (!file) return
    try {
      const media = mediaRef.current
      if (!media) throw new Error('Медиадвижок ещё подключается')
      await media.ensureAudio()
      await media.loadPad(index, file)
      loadedPads.current.add(index)
      setPads((current) => current.map((pad, padIndex) => padIndex === index ? { ...pad, name: file.name.replace(/\.[^.]+$/, ''), source: 'custom' } : pad))
      setError('')
    } catch (reason) {
      setError(reason instanceof Error ? reason.message : 'Не удалось загрузить сэмпл')
    }
  }

  function sendChat(event: FormEvent) {
    event.preventDefault()
    const text = chatInput.trim()
    if (!text) return
    sendControl({ type: 'chat', text })
    setChatInput('')
  }

  function leave() {
    sendControl({ type: 'leave' })
    onLeave()
  }

  async function copyRoomLink() {
    const link = publicRoomUrl(room.id)
    try {
      if (navigator.clipboard?.writeText) {
        await navigator.clipboard.writeText(link)
      } else {
        const field = document.createElement('textarea')
        field.value = link
        field.style.position = 'fixed'
        field.style.opacity = '0'
        document.body.appendChild(field)
        field.select()
        const copied = document.execCommand('copy')
        field.remove()
        if (!copied) throw new Error('copy failed')
      }
      setCopyStatus('Ссылка скопирована')
    } catch {
      setCopyStatus(`Не удалось скопировать автоматически. Ссылка: ${link}`)
    }
  }

  async function invite(event: FormEvent) {
    event.preventDefault()
    const nickname = inviteNickname.trim()
    if (!/^[A-Za-z0-9_]{3,32}$/.test(nickname)) {
      setInviteStatus({ kind: 'error', text: 'Введите никнейм: 3–32 латинские буквы, цифры или _.' })
      return
    }
    setInviting(true)
    setInviteStatus(null)
    try {
      await inviteToRoom(session.token, room.id, nickname)
      setInviteStatus({ kind: 'success', text: `Приглашение отправлено пользователю @${nickname}.` })
      setInviteNickname('')
    } catch (reason) {
      setInviteStatus({ kind: 'error', text: reason instanceof Error ? reason.message : 'Не удалось отправить приглашение' })
    } finally {
      setInviting(false)
    }
  }

  const remoteParticipants = participants.filter((p) => p.user_id !== selfId)

  return (
    <main className="studio-page">
      <AccountHeader
        user={session.user}
        onHome={onHome}
        onProfile={onProfile}
        onLogout={onLogout}
        className="studio-topbar"
        context={<div className="studio-room-title"><span className="section-kicker"><Radio size={14} /> РЕПЕТИЦИЯ</span><h1>{room.name}</h1></div>}
        actions={<div className="studio-actions">
          <span className={`connection-pill ${connection}`}><span className="status-dot" />{connection === 'online' ? 'В сети' : connection === 'connecting' ? 'Подключение' : 'Отключено'}</span>
          <button type="button" className="button button-secondary copy-link-button" onClick={() => void copyRoomLink()}><Copy size={18} /><span>Копировать ссылку</span></button>
          <button type="button" className="button button-secondary" onClick={leave}><LogOut size={18} /><span>Покинуть</span></button>
        </div>}
      />

      <div className="studio-notices" aria-live="polite">
        {copyStatus && <div className="form-message success" role="status"><Check size={16} />{copyStatus}</div>}
      </div>
      {error && <div className="studio-error form-message error" role="alert">{error}<button type="button" className="icon-button" onClick={() => setError('')} aria-label="Закрыть ошибку">×</button></div>}

      <div className="studio-layout">
        <aside className="participants-panel studio-panel">
          <div className="panel-heading"><span><Users size={18} /> Участники</span><b>{participants.length}/{room.max_participants}</b></div>
          <div className="participant-list">
            {participants.map((participant) => (
              <div className="participant-row" key={participant.user_id}>
                <span className="avatar">{participant.display_name.slice(0, 1).toUpperCase()}</span>
                <span className="participant-name"><strong>{participant.display_name}</strong><small>{participant.user_id === selfId ? 'Вы' : participant.muted ? 'Микрофон выключен' : 'В комнате'}</small></span>
                {participant.muted ? <MicOff size={16} className="danger-icon" /> : <span className="status-dot" />}
              </div>
            ))}
          </div>
          {isRoomOwner(room, session.user) && (
            <form className="invite-form" onSubmit={invite} noValidate>
              <label htmlFor="invite-nickname"><UserPlus size={16} />Пригласить по @нику</label>
              <div className="invite-input-row">
                <span className="invite-prefix" aria-hidden="true">@</span>
                <input id="invite-nickname" aria-label="Никнейм приглашаемого" value={inviteNickname} onChange={(event) => { setInviteNickname(event.target.value.replace(/@/g, '')); setInviteStatus(null) }} placeholder="nickname" pattern="[A-Za-z0-9_]{3,32}" minLength={3} maxLength={32} autoCapitalize="none" autoCorrect="off" spellCheck={false} required disabled={inviting} />
                <button type="submit" className="icon-button" disabled={inviting || !inviteNickname.trim()} aria-label="Отправить приглашение" title="Отправить приглашение"><Send size={17} /></button>
              </div>
              {inviteStatus && <p className={`invite-status ${inviteStatus.kind}`} role={inviteStatus.kind === 'error' ? 'alert' : 'status'}>{inviteStatus.text}</p>}
            </form>
          )}
          <div
            className="network-note"
            data-audio-sent={audioStats.sent}
            data-audio-received={audioStats.received}
            data-audio-decoded={audioStats.decodedScheduled}
            data-audio-capture-dropped={audioStats.captureDropped}
            data-audio-decode-dropped={audioStats.decodeDropped}
            data-audio-pending-dropped={audioStats.pendingDropped}
            data-audio-playback-resets={audioStats.playbackResets}
            data-audio-socket-dropped={audioStats.socketDropped}
            data-audio-jitter-ms={audioStats.jitterBufferMs}
            data-audio-output-latency-ms={audioStats.outputLatencyMs}
            data-video-sent={videoStats.sent}
            data-video-received={videoStats.received}
            data-video-skipped={videoStats.skipped}
            data-video-encode-failures={videoStats.encodeFailures}
            data-video-last-bytes={videoStats.lastBytes}
            data-video-max-bytes={videoStats.maxBytes}
          >
            <Radio size={15} />
            <span className="network-copy">
              <span>{network}</span>
              <span className="audio-stats" aria-label={`Opus: отправлено ${audioStats.sent}, принято ${audioStats.received}, декодировано и запланировано ${audioStats.decodedScheduled}`}>
                Opus ↑{audioStats.sent} ↓{audioStats.received} · декод. {audioStats.decodedScheduled}
              </span>
              <span className="audio-stats" aria-label={`JPEG: отправлено ${videoStats.sent}, принято ${videoStats.received}, пропущено ${videoStats.skipped}`}>
                JPEG ↑{videoStats.sent} ↓{videoStats.received} · ≤ 1300 Б
              </span>
            </span>
          </div>
        </aside>

        <section className="studio-main">
          <section className="studio-panel media-panel" data-audio-device={audioDeviceId} data-audio-mode={audioInputMode} data-video-width={videoStats.width} data-video-height={videoStats.height} data-video-quality={videoStats.quality}>
            <div className="panel-heading"><span><Camera size={18} /> Видео и звук</span><span className="media-hint">320×240 · Opus 48 кГц</span></div>
            <div className="video-grid">
              <div className="video-tile local-video-tile" data-local-user-id={selfId}>
                <video ref={localVideoRef} autoPlay muted playsInline data-local-user-id={selfId} />
                {!localStream && <div className="video-placeholder"><CameraOff size={26} /><span>Камера выключена</span></div>}
                <span className="video-name">Вы</span>
              </div>
              {remoteParticipants.map((participant) => (
                <div className="video-tile remote-video-tile" key={participant.user_id} data-remote-user-id={participant.user_id} data-remote-frames={remoteFrameCounts[participant.user_id] ?? 0}>
                  {frames[participant.user_id] ? <img src={frames[participant.user_id]} alt={`Видео: ${participant.display_name}`} data-remote-user-id={participant.user_id} /> : <div className="video-placeholder"><CameraOff size={26} /><span>Нет видео</span></div>}
                  <span className="video-name">{participant.display_name}</span>
                </div>
              ))}
            </div>
            <div className="media-controls">
              <button type="button" className={`button ${micEnabled ? 'button-secondary' : 'button-primary'}`} onClick={() => void toggleMicrophone()} disabled={!mediaReady || mediaBusy !== null}>{micEnabled ? <Mic size={18} /> : <MicOff size={18} />}{mediaBusy === 'microphone' ? 'Подключаем…' : micEnabled ? 'Микрофон включён' : 'Включить микрофон'}</button>
              <button type="button" className={`button ${cameraEnabled ? 'button-secondary' : 'button-primary'}`} onClick={() => void toggleCamera()} disabled={!mediaReady || mediaBusy !== null}>{cameraEnabled ? <Camera size={18} /> : <CameraOff size={18} />}{mediaBusy === 'camera' ? 'Подключаем…' : cameraEnabled ? 'Камера включена' : 'Включить камеру'}</button>
              <label className="gain-control"><Volume2 size={17} /><input aria-label="Громкость микрофона" type="range" min={0} max={1} step={0.05} value={gain} disabled={!mediaReady} onChange={(event) => { const value = Number(event.target.value); setGain(value); mediaRef.current?.setGain(value); sendControl({ type: 'set_gain', gain: value }) }} /></label>
            </div>
            <div className="audio-input-settings">
              <label>
                <span>Аудиовход</span>
                <select aria-label="Аудиовход" value={audioDeviceId} disabled={!mediaReady || mediaBusy !== null} onChange={(event) => void changeAudioInput(event.target.value, audioInputMode)}>
                  <option value="">Системный по умолчанию</option>
                  {audioDeviceId && !audioInputs.some((device) => device.deviceId === audioDeviceId) && <option value={audioDeviceId}>Сохранённый аудиовход</option>}
                  {audioInputs.filter((device) => device.deviceId && device.deviceId !== 'default').map((device, index) => (
                    <option value={device.deviceId} key={device.deviceId}>{device.label || `Аудиовход ${index + 1}`}</option>
                  ))}
                </select>
              </label>
              <label>
                <span>Режим входа</span>
                <select aria-label="Режим входа" value={audioInputMode} disabled={!mediaReady || mediaBusy !== null} onChange={(event) => void changeAudioInput(audioDeviceId, event.target.value as AudioInputMode)}>
                  <option value="voice">Микрофон · эхоподавление</option>
                  <option value="music">Музыка / line-in · без обработки</option>
                </select>
              </label>
              <p>Линейный вход и стереомикшер доступны только если их показывают ОС и драйвер. Для произвольного line-in эхоподавление не гарантируется; в музыкальном режиме AEC, autoGain и noiseSuppression выключены.</p>
            </div>
            <div className="level-meter" aria-label={`Уровень микрофона ${Math.round(level * 100)}%`}><span style={{ transform: `scaleX(${Math.min(1, level)})` }} /></div>
          </section>

          <section className="studio-panel sampler-panel">
            <div className="panel-heading"><span><Disc3 size={18} /> Семплер</span><span className="media-hint">8 пэдов · WAV / MP3</span></div>
            <div className="pads-grid">
              {pads.map((pad, index) => (
                <div className={`pad-wrap ${activePad === index ? 'active' : ''} ${pad.source ? 'loaded' : ''}`} key={index}>
                  <button type="button" className="sample-pad" onClick={() => void triggerPad(index)} disabled={!mediaReady}>
                    <span className="pad-number">{String(index + 1).padStart(2, '0')}</span>
                    <strong>{pad.name || 'Пустой пэд'}</strong>
                    <small>{pad.source ? 'Нажми для запуска' : 'Загрузить звук'}</small>
                  </button>
                  <button type="button" className="pad-upload" onClick={() => fileInputs.current[index]?.click()} aria-label={`Загрузить звук на пэд ${index + 1}`} disabled={!mediaReady}><Upload size={14} /></button>
                  <input className="visually-hidden" ref={(element) => { fileInputs.current[index] = element }} type="file" accept="audio/wav,audio/x-wav,audio/mpeg" disabled={!mediaReady} onChange={(event) => { void uploadPad(index, event.target.files?.[0]); event.target.value = '' }} />
                  <input className="pad-volume" aria-label={`Громкость пэда ${index + 1}`} type="range" min={0} max={1.5} step={0.05} value={pad.volume} disabled={!mediaReady} onChange={(event) => { const volume = Number(event.target.value); setPads((current) => current.map((item, itemIndex) => itemIndex === index ? { ...item, volume } : item)); mediaRef.current?.setPadVolume(index, volume) }} />
                </div>
              ))}
            </div>
          </section>

          <section className="studio-panel looper-panel">
            <div className="panel-heading">
              <span><Music2 size={18} /> Лупер</span>
              <span
                className={`loop-status ${loop.status}`}
                data-loop-state={loop.status}
                data-loop-position={loop.position.toFixed(3)}
                data-loop-duration={loop.duration.toFixed(3)}
              >
                {loop.status === 'empty'
                  ? 'Луп пуст'
                  : loop.status === 'recording'
                    ? `Запись · ${loop.position.toFixed(1)} с`
                    : `${loop.status === 'playing' ? 'Воспроизведение' : 'Пауза'} · ${loop.position.toFixed(1)} / ${loop.duration.toFixed(1)} с`}
              </span>
            </div>
            <div className="looper-content">
              <div className={`loop-visual ${loop.status}`}><span /><span /><span /><span /><span /><span /><span /><span /><span /><span /><span /><span /></div>
              <div className="looper-controls">
                <select aria-label="Источник записи" value={loopSource} onChange={(event) => setLoopSource(event.target.value as 'input' | 'bus')} disabled={!mediaReady || loop.status === 'recording'}>
                  <option value="input">С входа (мик / лайн)</option>
                  <option value="bus">С шины (семплер / луп)</option>
                </select>
                {loop.status === 'recording' ? <button type="button" className="button button-danger" onClick={() => mediaRef.current?.stopLoop()} disabled={!mediaReady}><Square size={17} />Стоп запись</button> : <button type="button" className="button button-primary" onClick={() => mediaRef.current?.startLoop(loopSource)} disabled={!mediaReady}><Circle size={17} />Запись</button>}
                <button type="button" className="button button-secondary" onClick={() => mediaRef.current?.toggleLoop()} disabled={!mediaReady || loop.status === 'empty' || loop.status === 'recording'}>{loop.status === 'playing' ? <Pause size={17} /> : <Play size={17} />}{loop.status === 'playing' ? 'Пауза' : 'Пуск'}</button>
                <button type="button" className="icon-button" onClick={() => mediaRef.current?.clearLoop()} disabled={!mediaReady || loop.status === 'empty'} aria-label="Очистить луп"><Trash2 size={18} /></button>
              </div>
            </div>
          </section>
        </section>

        <aside className="chat-panel studio-panel">
          <div className="panel-heading"><span><MessageSquare size={18} /> Чат комнаты</span><span className="media-hint">live</span></div>
          <div className="chat-messages">
            {messages.length === 0 ? <div className="chat-empty"><MessageSquare size={28} /><p>Сообщений пока нет.<br />Напишите музыкантам первыми.</p></div> : messages.map((message) => (
              <div className={`chat-message ${message.from === selfId ? 'own' : ''}`} key={message.id}>
                <div><strong>{message.fromName}</strong><time>{new Date(message.at * 1000).toLocaleTimeString('ru-RU', { hour: '2-digit', minute: '2-digit' })}</time></div>
                <p>{message.text}</p>
              </div>
            ))}
            <div ref={chatEndRef} />
          </div>
          <form className="chat-form" onSubmit={sendChat}>
            <input aria-label="Сообщение" value={chatInput} onChange={(event) => setChatInput(event.target.value)} placeholder="Сообщение…" maxLength={1000} />
            <button type="submit" className="button button-primary" disabled={!chatInput.trim() || connection !== 'online'} aria-label="Отправить сообщение"><Send size={18} /></button>
          </form>
          <div className="chat-tip"><Download size={14} /> Сообщения живут только во время репетиции</div>
        </aside>
      </div>
    </main>
  )
}
