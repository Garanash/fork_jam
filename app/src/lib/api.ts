export const API_URL = (import.meta.env.VITE_API_URL || 'https://forkjam.ru').replace(/\/$/, '')

export interface UserProfile {
  id: string
  username: string
  display_name: string
  provider: string
  nickname: string
  avatar_url?: string | null
}

export interface AuthResponse {
  token: string
  user: UserProfile
}

export type Session = AuthResponse

export interface RoomInfo {
  id: string
  name: string
  owner: string
  participants: number
  max_participants: number
  password_protected: boolean
}

export interface CreateRoomRequest {
  name: string
  max_participants: number
  password?: string | null
}

export interface Invitation {
  id?: string
  room: RoomInfo
  status: string
}

export interface Participant {
  user_id: string
  display_name: string
  muted: boolean
  gain: number
}

interface ApiErrorBody {
  error?: string
  detail?: string
}

export class ApiError extends Error {
  readonly status: number

  constructor(message: string, status: number) {
    super(message)
    this.name = 'ApiError'
    this.status = status
  }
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
    const message = typeof body === 'object' && body !== null
      ? 'error' in body
        ? String((body as ApiErrorBody).error)
        : 'detail' in body
          ? String((body as ApiErrorBody).detail)
          : `Ошибка сервера (${response.status})`
      : `Ошибка сервера (${response.status})`
    throw new ApiError(message, response.status)
  }
  return body as T
}

export function login(username: string, password: string) {
  return apiFetch<AuthResponse>('/auth/login', {
    method: 'POST',
    body: JSON.stringify({ username, password }),
  })
}

export function register(username: string, password: string, displayName: string) {
  return apiFetch<AuthResponse>('/auth/register', {
    method: 'POST',
    body: JSON.stringify({
      username,
      password,
      display_name: displayName || undefined,
    }),
  })
}

export function getMe(token: string) {
  return apiFetch<UserProfile>('/auth/me', {}, token)
}

export function exchangeOAuthGrant(grant: string) {
  return apiFetch<AuthResponse>('/auth/oauth/exchange', {
    method: 'POST',
    body: JSON.stringify({ grant }),
  })
}

export function oauthUrl(provider: 'google' | 'yandex' | 'vk') {
  const url = new URL(`${API_URL}/auth/oauth/${provider}/start`)
  url.searchParams.set('client', 'web')
  return url.toString()
}

export function updateProfile(token: string, displayName: string, nickname: string) {
  return apiFetch<UserProfile>('/profile', {
    method: 'PATCH',
    body: JSON.stringify({ display_name: displayName, nickname }),
  }, token)
}

export function listRooms(token: string) {
  return apiFetch<RoomInfo[]>('/rooms', {}, token)
}

export function getRoom(token: string, roomId: string) {
  return apiFetch<RoomInfo>(`/rooms/${encodeURIComponent(roomId)}`, {}, token)
}

export function createRoom(token: string, request: CreateRoomRequest) {
  return apiFetch<RoomInfo>('/rooms', {
    method: 'POST',
    body: JSON.stringify(request),
  }, token)
}

export function joinRoom(token: string, roomId: string, password?: string) {
  return apiFetch<RoomInfo | null>(`/rooms/${encodeURIComponent(roomId)}/join`, {
    method: 'POST',
    body: JSON.stringify(password ? { password } : {}),
  }, token)
}

export function inviteToRoom(token: string, roomId: string, nickname: string) {
  return apiFetch<unknown>(`/rooms/${encodeURIComponent(roomId)}/invitations`, {
    method: 'POST',
    body: JSON.stringify({ nickname }),
  }, token)
}

export function listInvitations(token: string) {
  return apiFetch<Invitation[]>('/invitations', {}, token)
}

export function isRoomOwner(room: RoomInfo, user: UserProfile) {
  return room.owner === user.id || room.owner === user.username || room.owner === user.nickname
}

export function publicRoomUrl(roomId: string) {
  return `${window.location.origin}/?room=${encodeURIComponent(roomId)}`
}

export function roomSocketUrl(roomId: string, token: string) {
  const wsBase = API_URL.replace(/^http/, 'ws')
  return `${wsBase}/ws/room/${encodeURIComponent(roomId)}?token=${encodeURIComponent(token)}`
}

export function mediaSocketUrl(roomId: string, token: string) {
  const wsBase = API_URL.replace(/^http/, 'ws')
  return `${wsBase}/ws/media/${encodeURIComponent(roomId)}?token=${encodeURIComponent(token)}`
}
