import { test, expect } from '@playwright/test'

test('регистрация, выход и повторный вход по логину и паролю', async ({ page }) => {
  const errors: string[] = []
  page.on('pageerror', (error) => errors.push(error.message))
  page.on('console', (message) => {
    if (message.type() === 'error') errors.push(message.text())
  })

  const username = `web${Date.now()}`
  const password = 'test-pass-123'
  const displayName = 'Новый музыкант'

  await page.goto('/')
  await page.getByLabel('Логин', { exact: true }).fill(username)
  await page.getByLabel('Отображаемое имя').fill(displayName)
  await page.getByLabel('Пароль', { exact: true }).fill(password)
  await page.getByRole('button', { name: 'Создать аккаунт' }).click()
  await expect(page.getByRole('heading', { name: 'Выбери комнату' })).toBeVisible()
  await expect(page.locator('.account-name')).toContainText(displayName)

  await page.getByRole('button', { name: 'Выйти из аккаунта' }).click()
  await expect(page.getByRole('heading', { name: 'С возвращением' })).toBeVisible()
  await page.getByLabel('Логин', { exact: true }).fill(username)
  await page.getByLabel('Пароль', { exact: true }).fill(password)
  await page.getByRole('button', { name: 'Войти', exact: true }).click()
  await expect(page.getByRole('heading', { name: 'Выбери комнату' })).toBeVisible()
  await expect(page.locator('.account-name')).toContainText(displayName)

  const metrics = await page.evaluate(() => {
    const resources = performance.getEntriesByType('resource') as PerformanceResourceTiming[]
    return {
      requests: resources.length + 1,
      encodedBytes: resources.reduce((total, resource) => total + resource.encodedBodySize, 0),
    }
  })
  console.log(`Production page: ${metrics.requests} requests, ${(metrics.encodedBytes / 1024).toFixed(1)} KiB encoded`)
  expect(errors).toEqual([])
})


test('ошибка загрузки комнат показывает сбой и позволяет повторить запрос', async ({ page }) => {
  await page.route('**/rooms', async (route) => {
    await route.fulfill({
      status: 503,
      contentType: 'application/json',
      headers: { 'access-control-allow-origin': '*' },
      body: JSON.stringify({ detail: 'Проверка состояния ошибки' }),
    })
  })

  await page.goto('/')
  await page.getByLabel('Логин', { exact: true }).fill('soundcheck')
  await page.getByLabel('Пароль', { exact: true }).fill('test-pass-123')
  await page.getByRole('button', { name: 'Войти', exact: true }).click()

  await expect(page.getByRole('alert')).toBeVisible()
  await expect(page.getByRole('heading', { name: 'Нет связи с сервером' })).toBeVisible()
  await expect(page.locator('.server-pill')).toContainText('Сервер недоступен')
  await expect(page.getByRole('heading', { name: 'Пока тихо' })).toHaveCount(0)

  await page.unroute('**/rooms')
  await page.getByRole('button', { name: 'Повторить', exact: true }).click()
  await expect(page.locator('.server-pill')).toContainText('Сервер доступен')
  await expect(page.getByRole('heading', { name: 'Нет связи с сервером' })).toHaveCount(0)
})
