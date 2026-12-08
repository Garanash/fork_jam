import { useCallback, useEffect, useState } from 'react'
import type { FormEvent } from 'react'
import { ArrowRight, LogOut, Music2, Plus, RefreshCw, Radio, Users } from 'lucide-react'
import { createRoom, listRooms, type RoomInfo, type Session } from '@/lib/api'

interface RoomsScreenProps {
  session: Session
  onJoin: (room: RoomInfo) => void
  onLogout: () => void
}

export function RoomsScreen({ session, onJoin, onLogout }: RoomsScreenProps) {
  const [rooms, setRooms] = useState<RoomInfo[]>([])
  const [loading, setLoading] = useState(true)
  const [creating, setCreating] = useState(false)
  const [name, setName] = useState('')
  const [maxParticipants, setMaxParticipants] = useState(8)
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
      const room = await createRoom(session.token, name.trim(), maxParticipants)
      onJoin(room)
    } catch (reason) {
      setError(reason instanceof Error ? reason.message : 'Не удалось создать комнату')
    } finally {
      setCreating(false)
    }
  }

  return (
    <main className="rooms-page">
      <header className="topbar">
        <div className="brand-lockup">
          <img src={`${import.meta.env.BASE_URL}emblem.png`} alt="fork_jam" />
          <span className="brand-word">fork_jam</span>
          <span className="brand-edition">WEB STUDIO</span>
        </div>
        <div className="account-area">
          <span className={`server-pill ${serverOnline === false ? 'offline' : ''}`}>{serverOnline !== false && <span className="status-dot" />}{serverOnline === null ? 'Проверяем сервер' : serverOnline ? 'Сервер доступен' : 'Сервер недоступен'}</span>
          <span className="account-name"><span className="avatar">{session.user.display_name.slice(0, 1).toUpperCase()}</span>{session.user.display_name}</span>
          <button type="button" className="icon-button" onClick={onLogout} aria-label="Выйти из аккаунта" title="Выйти"><LogOut size={19} /></button>
        </div>
      </header>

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
                      <div className="room-card-icon"><Music2 size={23} /></div>
                      <div className="room-card-copy">
                        <h3>{room.name}</h3>
                        <p><Users size={15} /> {room.participants} из {room.max_participants} участников</p>
                      </div>
                      <span className={`room-activity ${room.participants > 0 ? 'active' : ''}`}>{room.participants > 0 ? 'В эфире' : 'Свободна'}</span>
                      <button type="button" className="button button-secondary room-join" onClick={() => onJoin(room)} disabled={full} aria-label={`Войти в комнату ${room.name}`}>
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
                <input value={name} onChange={(event) => setName(event.target.value)} placeholder="Например, Вечерний джем" maxLength={80} required />
              </label>
              <label className="range-label">
                <span>Максимум участников <strong>{maxParticipants}</strong></span>
                <input type="range" min={2} max={16} step={1} value={maxParticipants} onChange={(event) => setMaxParticipants(Number(event.target.value))} />
                <span className="range-scale"><small>2</small><small>16</small></span>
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
