import { test, expect } from '@playwright/test'
import { createMockState, installLocalApi, installMockWebSocket, seedSession } from './local-api'

test('OAuth grant автоматически обменивается один раз, очищается из URL и сохраняет room', async ({ page }) => {
  const state = createMockState()
  await installLocalApi(page, state)
  await installMockWebSocket(page)

  await page.goto('/?room=room-open#oauth=valid-grant')

  await expect(page.getByRole('dialog')).toBeVisible()
  await expect(page.getByRole('heading', { name: 'Войти в «Открытый джем»' })).toBeVisible()
  expect(new URL(page.url()).hash).toBe('')
  expect(new URL(page.url()).searchParams.get('room')).toBe('room-open')
  expect(state.requests.filter((request) => request.path === '/auth/oauth/exchange')).toHaveLength(1)
  expect(state.requests.find((request) => request.path === '/auth/oauth/exchange')?.body).toEqual({ grant: 'valid-grant' })

  await page.getByRole('button', { name: 'Войти в репетицию' }).click()
  await expect(page.locator('.studio-room-title')).toContainText('Открытый джем')
  const join = state.requests.find((request) => request.path === '/rooms/room-open/join')
  expect(join?.body).toEqual({})
  expect(new URL(page.url()).searchParams.has('room')).toBe(false)
})

test('expired/used grant показывает понятную ошибку без ручного JWT', async ({ page }) => {
  const state = createMockState()
  await installLocalApi(page, state)

  await page.goto('/#oauth=used-grant')

  await expect(page.getByRole('alert')).toContainText('истекла или уже использована')
  await expect(page.getByRole('heading', { name: 'С возвращением' })).toBeVisible()
  await expect(page.getByRole('tab', { name: 'По токену' })).toHaveCount(0)
  await expect(page.getByLabel('Токен доступа')).toHaveCount(0)
  expect(new URL(page.url()).hash).toBe('')
})

test('OAuth открывается в той же вкладке с client=web', async ({ page }) => {
  const state = createMockState()
  await installLocalApi(page, state)
  await page.route('**/auth/oauth/google/start*', (route) => route.fulfill({ status: 204 }))
  await page.goto('/')

  const requestPromise = page.waitForRequest((request) => request.url().includes('/auth/oauth/google/start'))
  await page.getByRole('button', { name: 'Войти через Google' }).click()
  const request = await requestPromise
  expect(new URL(request.url()).searchParams.get('client')).toBe('web')
  expect(new URL(page.url()).pathname).toBe('/')
})

test('профиль восстанавливается через /auth/me, сохраняется и показывает duplicate 409', async ({ page }) => {
  const state = createMockState()
  await installLocalApi(page, state)
  await seedSession(page, state)

  await page.goto('/')
  await expect(page.getByRole('heading', { name: 'Выбери комнату' })).toBeVisible()
  expect(state.requests.some((request) => request.path === '/auth/me')).toBe(true)
  await expect(page.locator('.account-name')).toContainText('@alexey')
  await expect(page.locator('.account-name [data-slot="avatar-fallback"]')).toHaveText('АС')

  await page.getByRole('button', { name: /Личный кабинет:/ }).click()
  await page.getByLabel('Отображаемое имя', { exact: true }).fill('Новое имя')
  await page.getByLabel('Никнейм', { exact: true }).fill('taken')
  await page.getByRole('button', { name: 'Сохранить изменения' }).click()
  await expect(page.getByRole('alert')).toContainText('никнейм уже занят')

  await page.getByLabel('Никнейм', { exact: true }).fill('new_nick')
  await page.getByRole('button', { name: 'Сохранить изменения' }).click()
  await expect(page.getByRole('status').filter({ hasText: 'Профиль сохранён.' })).toBeVisible()
  await expect(page.locator('.account-name')).toContainText('@new_nick')
  const patch = state.requests.filter((request) => request.path === '/profile').at(-1)
  expect(patch?.body).toEqual({ display_name: 'Новое имя', nickname: 'new_nick' })
})

test('защищённая комната требует пароль, показывает ошибку и не помещает пароль в URL', async ({ page }) => {
  const state = createMockState()
  state.invitations = []
  await installLocalApi(page, state)
  await installMockWebSocket(page)
  await seedSession(page, state)
  await page.goto('/')

  await page.getByRole('button', { name: 'Войти в комнату Закрытая репетиция' }).click()
  await page.getByLabel('Пароль комнаты', { exact: true }).fill('wrong')
  await page.getByRole('button', { name: 'Войти в репетицию' }).click()
  await expect(page.getByRole('alert')).toContainText('Неверный пароль')

  await page.getByLabel('Пароль комнаты', { exact: true }).fill('correct-password')
  await page.getByRole('button', { name: 'Войти в репетицию' }).click()
  await expect(page.locator('.studio-room-title')).toContainText('Закрытая репетиция')
  expect(page.url()).not.toContain('correct-password')
  const joins = state.requests.filter((request) => request.path === '/rooms/room-protected/join')
  expect(joins.map((request) => request.body)).toEqual([{ password: 'wrong' }, { password: 'correct-password' }])
})

test('создание передаёт optional password, ссылка копируется, приглашение доступно только owner', async ({ page }) => {
  const state = createMockState()
  await installLocalApi(page, state)
  await installMockWebSocket(page)
  await seedSession(page, state)
  await page.context().grantPermissions(['clipboard-read', 'clipboard-write'])
  await page.goto('/')

  await page.getByLabel('Название комнаты').fill('Новая закрытая')
  await page.locator('.create-room-panel').getByLabel('Пароль комнаты').fill('room-secret')
  await page.getByRole('button', { name: 'Создать и войти' }).click()
  const create = state.requests.find((request) => request.method === 'POST' && request.path === '/rooms')
  expect(create?.body).toEqual({ name: 'Новая закрытая', max_participants: 8, password: 'room-secret' })
  await page.getByLabel('Пароль комнаты', { exact: true }).fill('correct-password')
  await page.getByRole('button', { name: 'Войти в репетицию' }).click()
  await expect(page.locator('.studio-room-title')).toContainText('Новая закрытая')

  await page.getByRole('button', { name: 'Копировать ссылку' }).click()
  await expect(page.getByRole('status').filter({ hasText: 'Ссылка скопирована' })).toBeVisible()
  const clipboard = await page.evaluate(() => navigator.clipboard.readText())
  expect(clipboard).toBe(`${new URL(page.url()).origin}/?room=room-created`)

  await expect(page.locator('.invite-form')).toBeVisible()
  await page.getByLabel('Никнейм приглашаемого').fill('@guitarist')
  await page.getByRole('button', { name: 'Отправить приглашение' }).click()
  await expect(page.locator('.invite-status.success')).toContainText('@guitarist')
  const invite = state.requests.find((request) => request.path === '/rooms/room-created/invitations')
  expect(invite?.body).toEqual({ nickname: 'guitarist' })
})

test('приглашённый входит из кабинета без пароля и не видит форму owner', async ({ page }) => {
  const state = createMockState()
  state.user = { ...state.user, id: 'user-2', username: 'guitarist', nickname: 'guitarist' }
  await installLocalApi(page, state)
  await installMockWebSocket(page)
  await seedSession(page, state)
  await page.goto('/')

  await page.getByRole('button', { name: /Личный кабинет:/ }).click()
  const invitation = page.locator('.invitation-card').filter({ hasText: 'Закрытая репетиция' })
  await invitation.getByRole('button', { name: 'Войти', exact: true }).click()

  await expect(page.locator('.studio-room-title')).toContainText('Закрытая репетиция')
  await expect(page.locator('.invite-form')).toHaveCount(0)
  const join = state.requests.find((request) => request.path === '/rooms/room-protected/join')
  expect(join?.body).toEqual({})
})
