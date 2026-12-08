export const API_URL = (import.meta.env.VITE_API_URL || 'https://forkjam.ru').replace(/\/$/, '')

export interface UserProfile {
  id: string
  username: string
  display_name: string
  provider: 'local' | 'google' | 'yandex' | 'vk'
}

export interface Session {
  token: string
  user: UserProfile
}

export interface RoomInfo {
  id: string
  name: string
  owner: string
  participants: number
  max_participants: number
}

export interface Participant {
  user_id: string
  display_name: string
  muted: boolean
  gain: number
}

interface ApiErrorBody {
  error?: string
}

export async function apiFetch<T>(
  path: string,
  options: RequestInit = {},
  token?: string,
): Promise<T> {
  const headers = new Headers(options.headers)
  headers.set('Accept', 'application/json')
  if (options.body) headers.set('Content-Type', 'application/json')
  if (token) headers.set('Authorization', `Bearer ${token}`)

  const response = await fetch(`${API_URL}${path}`, { ...options, headers })
  const text = await response.text()
  let body: unknown = null
  if (text) {
    try {
      body = JSON.parse(text)
    } catch {
      body = text
    }
  }
  if (!response.ok) {
    const message = typeof body === 'object' && body !== null && 'error' in body
      ? String((body as ApiErrorBody).error)
      : `Ошибка сервера (${response.status})`
    throw new Error(message)
  }
  return body as T
}

export function login(username: string, password: string) {
  return apiFetch<Session>('/auth/login', {
    method: 'POST',
    body: JSON.stringify({ username, password }),
  })
}

export function register(username: string, password: string, displayName: string) {
  return apiFetch<Session>('/auth/register', {
    method: 'POST',
    body: JSON.stringify({
      username,
      password,
      display_name: displayName || undefined,
    }),
  })
}

export async function validateToken(token: string): Promise<Session> {
  await apiFetch<unknown>('/rooms', {}, token)
  const payload = token.split('.')[1]
  if (!payload) throw new Error('Токен имеет неверный формат')
  try {
    const normalized = payload.replace(/-/g, '+').replace(/_/g, '/')
    const bytes = Uint8Array.from(atob(normalized), (char) => char.charCodeAt(0))
    const claims = JSON.parse(new TextDecoder().decode(bytes)) as {
      sub: string
      username: string
    }
    return {
      token,
      user: {
        id: claims.sub,
        username: claims.username,
        display_name: claims.username,
        provider: 'local',
      },
    }
  } catch {
    throw new Error('Не удалось прочитать токен')
  }
}

export function oauthUrl(provider: 'google' | 'yandex' | 'vk') {
  return `${API_URL}/auth/oauth/${provider}/start`
}

export function listRooms(token: string) {
  return apiFetch<RoomInfo[]>('/rooms', {}, token)
}

export function createRoom(token: string, name: string, maxParticipants: number) {
  return apiFetch<RoomInfo>('/rooms', {
    method: 'POST',
    body: JSON.stringify({ name, max_participants: maxParticipants }),
  }, token)
}

export function roomSocketUrl(roomId: string, token: string) {
  const wsBase = API_URL.replace(/^http/, 'ws')
  return `${wsBase}/ws/room/${encodeURIComponent(roomId)}?token=${encodeURIComponent(token)}`
}

export function mediaSocketUrl(roomId: string, token: string) {
  const wsBase = API_URL.replace(/^http/, 'ws')
  return `${wsBase}/ws/media/${encodeURIComponent(roomId)}?token=${encodeURIComponent(token)}`
}
