import { useCallback, useEffect, useState } from 'react'
import type { FormEvent } from 'react'
import { ArrowRight, LockKeyhole, Music2, Plus, Radio, RefreshCw, Users, X } from 'lucide-react'
import { AccountHeader } from '@/components/AccountHeader'
import { createRoom, listRooms, type RoomInfo, type Session } from '@/lib/api'

interface RoomsScreenProps {
  session: Session
  onJoinRequest: (room: RoomInfo) => void
  onHome: () => void
  onProfile: () => void
  onLogout: () => void
  linkLoading: boolean
  linkError: string
  onDismissLinkError: () => void
}

export function RoomsScreen({
  session,
  onJoinRequest,
  onHome,
  onProfile,
  onLogout,
  linkLoading,
  linkError,
  onDismissLinkError,
}: RoomsScreenProps) {
  const [rooms, setRooms] = useState<RoomInfo[]>([])
  const [loading, setLoading] = useState(true)
  const [creating, setCreating] = useState(false)
  const [name, setName] = useState('')
  const [maxParticipants, setMaxParticipants] = useState(8)
  const [password, setPassword] = useState('')
  const [error, setError] = useState('')
  const [roomsLoaded, setRoomsLoaded] = useState(false)
  const [serverOnline, setServerOnline] = useState<boolean | null>(null)

  const refresh = useCallback(async () => {
    setLoading(true)
    setError('')
    setServerOnline(null)
    try {
      setRooms(await listRooms(session.token))
      setRoomsLoaded(true)
      setServerOnline(true)
    } catch (reason) {
      setServerOnline(false)
      setError(reason instanceof Error ? reason.message : 'Не удалось загрузить комнаты')
    } finally {
      setLoading(false)
    }
  }, [session.token])

  useEffect(() => { void refresh() }, [refresh])

  async function submit(event: FormEvent) {
    event.preventDefault()
    if (!name.trim()) return
    setCreating(true)
    setError('')
    try {
      const room = await createRoom(session.token, {
        name: name.trim(),
        max_participants: maxParticipants,
        password: password || null,
      })
      setName('')
      setPassword('')
      onJoinRequest(room)
    } catch (reason) {
      setError(reason instanceof Error ? reason.message : 'Не удалось создать комнату')
    } finally {
      setCreating(false)
    }
  }

  return (
    <main className="rooms-page">
      <AccountHeader
        user={session.user}
        onHome={onHome}
        onProfile={onProfile}
        onLogout={onLogout}
        actions={<span className={`server-pill ${serverOnline === false ? 'offline' : ''}`}>{serverOnline !== false && <span className="status-dot" />}{serverOnline === null ? 'Проверяем сервер' : serverOnline ? 'Сервер доступен' : 'Сервер недоступен'}</span>}
      />

      <div className="rooms-content">
        <section className="rooms-heading">
          <div>
            <span className="section-kicker"><Radio size={15} /> ТВОЯ СТУДИЯ</span>
            <h1>Выбери комнату</h1>
            <p>Подключись к музыкантам или создай новую репетицию.</p>
          </div>
          <button type="button" className="button button-secondary" onClick={() => void refresh()} disabled={loading}>
            <RefreshCw size={18} className={loading ? 'spin' : ''} /> Обновить
          </button>
        </section>

        {linkLoading && <div className="form-message link-message" role="status"><RefreshCw size={17} className="spin" />Открываем комнату по ссылке…</div>}
        {linkError && <div className="form-message error link-message" role="alert"><span>Не удалось открыть комнату по ссылке: {linkError}</span><button type="button" className="icon-button" onClick={onDismissLinkError} aria-label="Закрыть ошибку ссылки"><X size={17} /></button></div>}
        {error && <div className="form-message error" role="alert">{error}</div>}

        <div className="rooms-grid">
          <section className="room-list" aria-label="Доступные комнаты">
            <div className="section-title-row"><h2>Доступные комнаты</h2><span>{rooms.length}</span></div>
            {loading && rooms.length === 0 ? (
              <div className="empty-state"><RefreshCw className="spin" size={28} /><h3>Загружаем комнаты</h3><p>Связываемся с основным сервером…</p></div>
            ) : !roomsLoaded ? (
              <div className="empty-state"><Radio size={34} /><h3>Нет связи с сервером</h3><p>Комнаты не загружены. Проверьте подключение и попробуйте ещё раз.</p><button type="button" className="button button-secondary" onClick={() => void refresh()}><RefreshCw size={17} />Повторить</button></div>
            ) : rooms.length === 0 ? (
              <div className="empty-state"><Music2 size={34} /><h3>Пока тихо</h3><p>Создай первую репетиционную комнату и позови музыкантов.</p></div>
            ) : (
              <div className="room-cards">
                {rooms.map((room) => {
                  const full = room.participants >= room.max_participants
                  return (
                    <article className="room-card" key={room.id}>
                      <div className="room-card-icon">{room.password_protected ? <LockKeyhole size={22} /> : <Music2 size={23} />}</div>
                      <div className="room-card-copy">
                        <h3>{room.name}</h3>
                        <p><Users size={15} /> {room.participants} из {room.max_participants} участников</p>
                      </div>
                      <span className={`room-activity ${room.participants > 0 ? 'active' : ''}`}>{room.password_protected ? 'По паролю' : room.participants > 0 ? 'В эфире' : 'Свободна'}</span>
                      <button type="button" className="button button-secondary room-join" onClick={() => onJoinRequest(room)} disabled={full} aria-label={`Войти в комнату ${room.name}`}>
                        {full ? 'Заполнена' : 'Войти'} {!full && <ArrowRight size={18} />}
                      </button>
                    </article>
                  )
                })}
              </div>
            )}
          </section>

          <aside className="create-room-panel">
            <div className="create-room-icon"><Plus size={24} /></div>
            <h2>Новая репетиция</h2>
            <p>Комната появится в общем списке сразу после создания.</p>
            <form onSubmit={submit}>
              <label>Название комнаты
                <input value={name} onChange={(event) => setName(event.target.value)} placeholder="Например, Вечерний джем" maxLength={80} required disabled={creating} />
              </label>
              <label className="range-label">
                <span>Максимум участников <strong>{maxParticipants}</strong></span>
                <input type="range" min={2} max={16} step={1} value={maxParticipants} onChange={(event) => setMaxParticipants(Number(event.target.value))} disabled={creating} />
                <span className="range-scale"><small>2</small><small>16</small></span>
              </label>
              <label>Пароль комнаты <span className="optional">необязательно</span>
                <input type="password" value={password} onChange={(event) => setPassword(event.target.value)} placeholder="Оставьте пустым для открытой комнаты" autoComplete="new-password" maxLength={128} disabled={creating} />
              </label>
              <button className="button button-primary button-wide" type="submit" disabled={creating || !name.trim()}>
                <Plus size={19} />{creating ? 'Создаём…' : 'Создать и войти'}
              </button>
            </form>
            <div className="create-room-note"><Users size={17} /> До 16 музыкантов в одной комнате</div>
          </aside>
        </div>
      </div>
    </main>
  )
}
