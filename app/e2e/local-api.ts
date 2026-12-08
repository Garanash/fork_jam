import type { Page } from '@playwright/test'

export interface MockUser {
  id: string
  username: string
  display_name: string
  provider: string
  nickname: string
  avatar_url?: string | null
}

export interface MockRoom {
  id: string
  name: string
  owner: string
  participants: number
  max_participants: number
  password_protected: boolean
}

export interface MockState {
  user: MockUser
  rooms: MockRoom[]
  invitations: Array<{ id: string; status: string; room: MockRoom }>
  requests: Array<{ method: string; path: string; body: Record<string, unknown> }>
}

export function createMockState(): MockState {
  const openRoom: MockRoom = {
    id: 'room-open',
    name: 'Открытый джем',
    owner: 'user-1',
    participants: 1,
    max_participants: 8,
    password_protected: false,
  }
  const protectedRoom: MockRoom = {
    id: 'room-protected',
    name: 'Закрытая репетиция',
    owner: 'user-1',
    participants: 1,
    max_participants: 6,
    password_protected: true,
  }
  return {
    user: {
      id: 'user-1',
      username: 'soundcheck',
      display_name: 'Алексей Смирнов',
      provider: 'google',
      nickname: 'alexey',
      avatar_url: null,
    },
    rooms: [openRoom, protectedRoom],
    invitations: [{ id: 'invite-1', status: 'invited', room: protectedRoom }],
    requests: [],
  }
}

export async function installLocalApi(page: Page, state: MockState) {
  await page.route(/^https?:\/\/(?:forkjam\.ru|127\.0\.0\.1:18080)\/(?:auth\/|rooms(?:\/|$)|profile$|invitations$|ws\/)/, async (route) => {
    const request = route.request()
    const method = request.method()
    const url = new URL(request.url())
    const path = url.pathname
    const body = request.postDataJSON() as Record<string, unknown> | undefined
    state.requests.push({ method, path, body: body ?? {} })

    const json = (status: number, value: unknown) => route.fulfill({
      status,
      contentType: 'application/json',
      body: JSON.stringify(value),
    })
    const session = { token: 'local-jwt', user: state.user }

    if (method === 'POST' && path === '/auth/login') return json(200, session)
    if (method === 'POST' && path === '/auth/register') return json(200, session)
    if (method === 'GET' && path === '/auth/me') return json(200, state.user)
    if (method === 'POST' && path === '/auth/oauth/exchange') {
      if (body?.grant !== 'valid-grant') return json(410, { error: 'Grant expired or used' })
      return json(200, session)
    }
    if (method === 'PATCH' && path === '/profile') {
      if (body?.nickname === 'taken') return json(409, { error: 'Nickname already exists' })
      state.user = {
        ...state.user,
        display_name: String(body?.display_name),
        nickname: String(body?.nickname),
      }
      return json(200, state.user)
    }
    if (method === 'GET' && path === '/rooms') return json(200, state.rooms)
    if (method === 'POST' && path === '/rooms') {
      const room: MockRoom = {
        id: 'room-created',
        name: String(body?.name),
        owner: state.user.id,
        participants: 0,
        max_participants: Number(body?.max_participants),
        password_protected: Boolean(body?.password),
      }
      state.rooms.push(room)
      return json(200, room)
    }
    if (method === 'GET' && path === '/invitations') return json(200, state.invitations)

    const roomMatch = path.match(/^\/rooms\/([^/]+)$/)
    if (method === 'GET' && roomMatch) {
      const room = state.rooms.find((item) => item.id === roomMatch[1])
      return room ? json(200, room) : json(404, { error: 'Room not found' })
    }
    const joinMatch = path.match(/^\/rooms\/([^/]+)\/join$/)
    if (method === 'POST' && joinMatch) {
      const room = state.rooms.find((item) => item.id === joinMatch[1])
      if (!room) return json(404, { error: 'Room not found' })
      const invited = state.invitations.some((item) => item.room.id === room.id && item.status === 'invited')
      if (room.password_protected && !invited && body?.password !== 'correct-password') {
        return json(403, { error: 'Invalid password' })
      }
      return json(200, room)
    }
    const inviteMatch = path.match(/^\/rooms\/([^/]+)\/invitations$/)
    if (method === 'POST' && inviteMatch) {
      if (!state.rooms.some((item) => item.id === inviteMatch[1] && item.owner === state.user.id)) {
        return json(403, { error: 'Owner only' })
      }
      if (body?.nickname === 'missing') return json(404, { error: 'User not found' })
      return json(201, { status: 'pending' })
    }
    return json(404, { error: `No local mock for ${method} ${path}` })
  })
}

export async function seedSession(page: Page, state: MockState) {
  await page.addInitScript((user) => {
    localStorage.setItem('fork-jam-session', JSON.stringify({ token: 'local-jwt', user }))
  }, state.user)
}

export async function installMockWebSocket(page: Page) {
  await page.addInitScript(() => {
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
      binaryType: BinaryType = 'blob'
      readyState = 0
      onopen: ((event: Event) => void) | null = null
      onmessage: ((event: MessageEvent) => void) | null = null
      onerror: ((event: Event) => void) | null = null
      onclose: ((event: CloseEvent) => void) | null = null

      constructor(public readonly url: string) {
        setTimeout(() => {
          this.readyState = 1
          this.onopen?.(new Event('open'))
        }, 0)
      }

      send() {}
      close() {
        this.readyState = 3
        this.onclose?.(new CloseEvent('close'))
      }
      addEventListener() {}
      removeEventListener() {}
      dispatchEvent() { return true }
    }
    window.WebSocket = LocalWebSocket as unknown as typeof WebSocket
  })
}
