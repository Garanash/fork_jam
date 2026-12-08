import { useState } from 'react'
import type { FormEvent } from 'react'
import { Eye, EyeOff, LogIn, Music2, Radio, ShieldCheck, UserPlus, Zap } from 'lucide-react'
import { login, oauthUrl, register, type Session } from '@/lib/api'

interface AuthScreenProps {
  onAuthenticated: (session: Session) => void
  oauthPending?: boolean
  initialError?: string
}

const asset = (name: string) => `${import.meta.env.BASE_URL}${name}`

export function AuthScreen({ onAuthenticated, oauthPending = false, initialError = '' }: AuthScreenProps) {
  const [username, setUsername] = useState('')
  const [displayName, setDisplayName] = useState('')
  const [password, setPassword] = useState('')
  const [showPassword, setShowPassword] = useState(false)
  const [busy, setBusy] = useState<'login' | 'register' | null>(null)
  const [error, setError] = useState('')

  async function run(action: 'login' | 'register') {
    setError('')
    setBusy(action)
    try {
      const session = action === 'login'
        ? await login(username.trim(), password)
        : await register(username.trim(), password, displayName.trim())
      onAuthenticated(session)
    } catch (reason) {
      setError(reason instanceof Error ? reason.message : 'Не удалось выполнить вход')
    } finally {
      setBusy(null)
    }
  }

  function submit(event: FormEvent) {
    event.preventDefault()
    if (username.trim() && password) void run('login')
  }

  const disabled = busy !== null || oauthPending
  const visibleError = error || initialError

  return (
    <main className="auth-layout">
      <section className="auth-brand" aria-label="О fork_jam">
        <div className="brand-lockup brand-lockup-large">
          <img src={asset('emblem.png')} alt="fork_jam" className="brand-emblem" />
          <span className="brand-word">fork_jam</span>
        </div>
        <div className="auth-brand-copy">
          <div className="live-label"><Radio size={16} /> ОНЛАЙН-СТУДИЯ</div>
          <h1>Репетируйте вместе.<br />Где бы вы ни были.</h1>
          <p>Звук, видео, семплер и лупер в одной комнате — без сложной настройки.</p>
        </div>
        <div className="auth-benefits">
          <div><Zap size={20} /><span><strong>Низкая задержка</strong><small>Opus 5 мс и живой медиаканал</small></span></div>
          <div><Music2 size={20} /><span><strong>Музыкальные инструменты</strong><small>Пэды и лупер встроены в комнату</small></span></div>
          <div><ShieldCheck size={20} /><span><strong>Защищённое подключение</strong><small>HTTPS, WSS и личный аккаунт</small></span></div>
        </div>
        <p className="auth-server"><span className="status-dot" /> Основной сервер · forkjam.ru</p>
      </section>

      <section className="auth-panel-wrap">
        <div className="auth-panel">
          <div className="auth-panel-heading">
            <span className="auth-mobile-logo"><img src={asset('emblem.png')} alt="" /> fork_jam</span>
            <h2>{oauthPending ? 'Завершаем вход' : 'С возвращением'}</h2>
            <p>{oauthPending ? 'Проверяем данные провайдера, это займёт несколько секунд' : 'Войдите в студию или создайте аккаунт'}</p>
          </div>

          {oauthPending ? (
            <div className="oauth-progress" role="status"><span className="spinner" />Безопасно получаем ваш профиль…</div>
          ) : (
            <>
              <form onSubmit={submit} className="auth-form">
                <label>Логин
                  <input autoComplete="username" value={username} onChange={(event) => setUsername(event.target.value)} placeholder="Ваш логин" minLength={1} maxLength={64} required disabled={disabled} />
                </label>
                <label>Отображаемое имя <span className="optional">для регистрации</span>
                  <input autoComplete="nickname" value={displayName} onChange={(event) => setDisplayName(event.target.value)} placeholder="Например, Алексей" maxLength={64} disabled={disabled} />
                </label>
                <label>Пароль
                  <span className="password-field">
                    <input type={showPassword ? 'text' : 'password'} autoComplete="current-password" value={password} onChange={(event) => setPassword(event.target.value)} placeholder="Ваш пароль" required disabled={disabled} />
                    <button type="button" className="icon-button" aria-label={showPassword ? 'Скрыть пароль' : 'Показать пароль'} onClick={() => setShowPassword((value) => !value)} disabled={disabled}>{showPassword ? <EyeOff size={19} /> : <Eye size={19} />}</button>
                  </span>
                </label>
                <button className="button button-primary button-wide" type="submit" disabled={disabled || !username.trim() || !password}>
                  <LogIn size={19} />{busy === 'login' ? 'Входим…' : 'Войти'}
                </button>
                <button className="button button-secondary button-wide" type="button" disabled={disabled || !username.trim() || !password} onClick={() => void run('register')}>
                  <UserPlus size={19} />{busy === 'register' ? 'Создаём…' : 'Создать аккаунт'}
                </button>
              </form>

              <div className="auth-divider"><span>или продолжить через</span></div>
              <div className="oauth-row">
                {(['google', 'yandex', 'vk'] as const).map((provider) => (
                  <button key={provider} type="button" className="oauth-button" disabled={disabled} onClick={() => window.location.assign(oauthUrl(provider))} aria-label={`Войти через ${provider === 'vk' ? 'ВКонтакте' : provider === 'yandex' ? 'Яндекс' : 'Google'}`}>
                    <img src={asset(`${provider}.png`)} alt="" />
                    <span>{provider === 'vk' ? 'VK' : provider === 'yandex' ? 'Яндекс' : 'Google'}</span>
                  </button>
                ))}
              </div>
            </>
          )}
          {visibleError && <div className="form-message error" role="alert">{visibleError}</div>}
          <p className="auth-legal">Продолжая, вы соглашаетесь с правилами использования сервиса.</p>
        </div>
      </section>
    </main>
  )
}
