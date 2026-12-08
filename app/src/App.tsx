import { useCallback, useEffect, useRef, useState } from 'react'
import { RefreshCw } from 'lucide-react'
import './App.css'
import { AuthScreen } from '@/components/AuthScreen'
import { JoinRoomDialog } from '@/components/JoinRoomDialog'
import { ProfileScreen } from '@/components/ProfileScreen'
import { RoomsScreen } from '@/components/RoomsScreen'
import { StudioScreen } from '@/components/StudioScreen'
import {
  ApiError,
  exchangeOAuthGrant,
  getMe,
  getRoom,
  type RoomInfo,
  type Session,
  type UserProfile,
} from '@/lib/api'

const STORAGE_KEY = 'fork-jam-session'
const PENDING_ROOM_KEY = 'fork-jam-pending-room'

function restoreSession(): Session | null {
  try {
    const stored = localStorage.getItem(STORAGE_KEY)
    return stored ? JSON.parse(stored) as Session : null
  } catch {
    localStorage.removeItem(STORAGE_KEY)
    return null
  }
}

function consumeOAuthGrant(): string | null {
  const url = new URL(window.location.href)
  const hash = new URLSearchParams(url.hash.replace(/^#/, ''))
  const grant = hash.get('oauth')
  if (!grant) return null
  hash.delete('oauth')
  url.hash = hash.toString()
  window.history.replaceState(null, '', `${url.pathname}${url.search}${url.hash}`)
  return grant
}

function queryRoomId(): string | null {
  return new URLSearchParams(window.location.search).get('room')
}

function storedRoomId(): string | null {
  try {
    return sessionStorage.getItem(PENDING_ROOM_KEY)
  } catch {
    return null
  }
}

function rememberRoomId(roomId: string) {
  try {
    sessionStorage.setItem(PENDING_ROOM_KEY, roomId)
  } catch {
    // Query remains available for password login when storage is unavailable.
  }
}

const initialOAuthGrant = consumeOAuthGrant()
const initialOAuthExchange = initialOAuthGrant ? exchangeOAuthGrant(initialOAuthGrant) : null
const initialQueryRoom = queryRoomId()
if (initialQueryRoom) rememberRoomId(initialQueryRoom)

export default function App() {
  const [session, setSession] = useState<Session | null>(restoreSession)
  const [room, setRoom] = useState<RoomInfo | null>(null)
  const [view, setView] = useState<'rooms' | 'profile'>('rooms')
  const [joinCandidate, setJoinCandidate] = useState<RoomInfo | null>(null)
  const [pendingRoomId, setPendingRoomId] = useState<string | null>(() => initialQueryRoom || storedRoomId())
  const [linkLoading, setLinkLoading] = useState(false)
  const [linkError, setLinkError] = useState('')
  const [initializing, setInitializing] = useState(Boolean(initialOAuthGrant || session))
  const [initializationError, setInitializationError] = useState('')
  const [authError, setAuthError] = useState('')
  const initialSession = useRef(session)

  const authenticate = useCallback((next: Session) => {
    localStorage.setItem(STORAGE_KEY, JSON.stringify(next))
    setSession(next)
    setAuthError('')
    setView('rooms')
  }, [])

  const logout = useCallback(() => {
    localStorage.removeItem(STORAGE_KEY)
    setSession(null)
    setRoom(null)
    setView('rooms')
    setJoinCandidate(null)
    setLinkError('')
    setAuthError('')
  }, [])

  const clearPendingRoom = useCallback(() => {
    setPendingRoomId(null)
    try {
      sessionStorage.removeItem(PENDING_ROOM_KEY)
    } catch {
      // The URL is still cleared below.
    }
    const url = new URL(window.location.href)
    url.searchParams.delete('room')
    window.history.replaceState(null, '', `${url.pathname}${url.search}${url.hash}`)
  }, [])

  useEffect(() => {
    let active = true

    async function initialize() {
      if (initialOAuthExchange) {
        try {
          const next = await initialOAuthExchange
          if (active) authenticate(next)
        } catch (reason) {
          if (!active) return
          localStorage.removeItem(STORAGE_KEY)
          setSession(null)
          if (reason instanceof ApiError && [400, 401, 403, 404, 409, 410].includes(reason.status)) {
            setAuthError('Ссылка для входа недействительна, истекла или уже использована. Запустите вход через провайдера ещё раз.')
          } else {
            setAuthError(reason instanceof Error ? reason.message : 'Не удалось завершить вход через провайдера')
          }
        } finally {
          if (active) setInitializing(false)
        }
        return
      }

      const saved = initialSession.current
      if (!saved?.token) {
        if (active) setInitializing(false)
        return
      }
      try {
        const user = await getMe(saved.token)
        if (active) authenticate({ token: saved.token, user })
      } catch (reason) {
        if (!active) return
        if (reason instanceof ApiError && reason.status === 401) {
          localStorage.removeItem(STORAGE_KEY)
          setSession(null)
          setAuthError('Сессия истекла. Войдите в аккаунт ещё раз.')
        } else {
          setInitializationError(reason instanceof Error ? reason.message : 'Не удалось восстановить профиль')
        }
      } finally {
        if (active) setInitializing(false)
      }
    }

    void initialize()
    return () => { active = false }
  }, [authenticate])

  useEffect(() => {
    if (!session?.token || !pendingRoomId || room || joinCandidate) return
    let active = true
    setLinkLoading(true)
    setLinkError('')
    getRoom(session.token, pendingRoomId)
      .then((linkedRoom) => {
        if (active) setJoinCandidate(linkedRoom)
      })
      .catch((reason) => {
        if (active) setLinkError(reason instanceof Error ? reason.message : 'Не удалось открыть комнату по ссылке')
      })
      .finally(() => {
        if (active) setLinkLoading(false)
      })
    return () => { active = false }
  }, [session?.token, pendingRoomId, room, joinCandidate])

  function updateUser(user: UserProfile) {
    setSession((current) => {
      if (!current) return current
      const next = { ...current, user }
      localStorage.setItem(STORAGE_KEY, JSON.stringify(next))
      return next
    })
  }

  function openProfile() {
    setRoom(null)
    setJoinCandidate(null)
    setView('profile')
  }

  function openRooms() {
    setRoom(null)
    setJoinCandidate(null)
    setView('rooms')
  }

  function joined(joinedRoom: RoomInfo) {
    clearPendingRoom()
    setJoinCandidate(null)
    setView('rooms')
    setRoom(joinedRoom)
  }

  if (initializing) {
    return <main className="app-loading" role="status"><span className="spinner" /><h1>Подключаем fork_jam</h1><p>Восстанавливаем аккаунт и рабочее пространство…</p></main>
  }

  if (initializationError) {
    return (
      <main className="app-loading">
        <h1>Не удалось восстановить сессию</h1>
        <p className="form-message error" role="alert">{initializationError}</p>
        <button type="button" className="button button-primary" onClick={() => window.location.reload()}><RefreshCw size={18} />Повторить</button>
        <button type="button" className="button button-secondary" onClick={logout}>Вернуться ко входу</button>
      </main>
    )
  }

  if (!session) return <AuthScreen onAuthenticated={authenticate} oauthPending={Boolean(initialOAuthGrant && initializing)} initialError={authError} />

  return (
    <>
      {room ? (
        <StudioScreen
          session={session}
          room={room}
          onLeave={openRooms}
          onHome={openRooms}
          onProfile={openProfile}
          onLogout={logout}
        />
      ) : view === 'profile' ? (
        <ProfileScreen
          session={session}
          onUserUpdated={updateUser}
          onJoin={joined}
          onHome={openRooms}
          onProfile={openProfile}
          onLogout={logout}
        />
      ) : (
        <RoomsScreen
          session={session}
          onJoinRequest={setJoinCandidate}
          onHome={openRooms}
          onProfile={openProfile}
          onLogout={logout}
          linkLoading={linkLoading}
          linkError={linkError}
          onDismissLinkError={() => { setLinkError(''); clearPendingRoom() }}
        />
      )}
      {joinCandidate && !room && (
        <JoinRoomDialog
          room={joinCandidate}
          token={session.token}
          onJoined={joined}
          onCancel={() => { setJoinCandidate(null); if (pendingRoomId) clearPendingRoom() }}
        />
      )}
    </>
  )
}
