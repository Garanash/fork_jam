import { test, expect } from '@playwright/test'
import { createMockState, installLocalApi, installMockWebSocket } from './local-api'

test('основные экраны адаптивны и не дают ошибок консоли или 404', async ({ page }) => {
  const state = createMockState()
  const errors: string[] = []
  const missing: string[] = []
  page.on('pageerror', (error) => errors.push(error.message))
  page.on('console', (message) => { if (message.type() === 'error') errors.push(message.text()) })
  page.on('response', (response) => { if (response.status() === 404) missing.push(response.url()) })
  await installLocalApi(page, state)
  await installMockWebSocket(page)

  await page.goto('/')
  await page.screenshot({ path: 'test-results/local-auth-desktop.png', fullPage: true })
  await page.setViewportSize({ width: 375, height: 812 })
  await page.screenshot({ path: 'test-results/local-auth-mobile.png', fullPage: true })
  expect(await page.evaluate(() => document.documentElement.scrollWidth > document.documentElement.clientWidth)).toBe(false)

  await page.getByLabel('Логин', { exact: true }).fill('soundcheck')
  await page.getByLabel('Пароль', { exact: true }).fill('local-password')
  await page.getByRole('button', { name: 'Войти', exact: true }).click()
  await expect(page.getByRole('heading', { name: 'Выбери комнату' })).toBeVisible()
  await page.screenshot({ path: 'test-results/local-rooms-mobile.png', fullPage: true })
  expect(await page.evaluate(() => document.documentElement.scrollWidth > document.documentElement.clientWidth)).toBe(false)

  await page.setViewportSize({ width: 1440, height: 960 })
  await page.screenshot({ path: 'test-results/local-rooms-desktop.png', fullPage: true })
  await page.getByRole('button', { name: /Личный кабинет:/ }).click()
  await expect(page.getByRole('heading', { name: 'Ваш профиль' })).toBeVisible()
  await page.screenshot({ path: 'test-results/local-profile-desktop.png', fullPage: true })

  await page.goto('/?room=room-open')
  await expect(page.getByRole('dialog')).toBeVisible()
  await page.screenshot({ path: 'test-results/local-join-dialog.png', fullPage: true })
  await page.getByRole('button', { name: 'Войти в репетицию' }).click()
  await expect(page.locator('.studio-room-title')).toContainText('Открытый джем')
  await page.screenshot({ path: 'test-results/local-studio-desktop.png', fullPage: true })

  await page.setViewportSize({ width: 375, height: 812 })
  await page.screenshot({ path: 'test-results/local-studio-mobile.png', fullPage: true })
  expect(await page.evaluate(() => document.documentElement.scrollWidth > document.documentElement.clientWidth)).toBe(false)
  expect(errors).toEqual([])
  expect(missing).toEqual([])
})
