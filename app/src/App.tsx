import { useState } from 'react'
import './App.css'
import { AuthScreen } from '@/components/AuthScreen'
import { RoomsScreen } from '@/components/RoomsScreen'
import { StudioScreen } from '@/components/StudioScreen'
import type { RoomInfo, Session } from '@/lib/api'

const STORAGE_KEY = 'fork-jam-session'

function restoreSession(): Session | null {
  try {
    const stored = localStorage.getItem(STORAGE_KEY)
    return stored ? JSON.parse(stored) as Session : null
  } catch {
    localStorage.removeItem(STORAGE_KEY)
    return null
  }
}

export default function App() {
  const [session, setSession] = useState<Session | null>(restoreSession)
  const [room, setRoom] = useState<RoomInfo | null>(null)

  function authenticate(next: Session) {
    localStorage.setItem(STORAGE_KEY, JSON.stringify(next))
    setSession(next)
  }

  function logout() {
    localStorage.removeItem(STORAGE_KEY)
    setSession(null)
    setRoom(null)
  }

  if (!session) return <AuthScreen onAuthenticated={authenticate} />
  if (room) return <StudioScreen session={session} room={room} onLeave={() => setRoom(null)} />
  return <RoomsScreen session={session} onJoin={setRoom} onLogout={logout} />
}
