import { useCallback, useEffect, useState } from 'react'
import type { FormEvent } from 'react'
import { ArrowRight, AtSign, Check, Inbox, RefreshCw, Save, UserRound } from 'lucide-react'
import { AccountHeader } from '@/components/AccountHeader'
import { UserAvatar } from '@/components/UserAvatar'
import {
  ApiError,
  joinRoom,
  listInvitations,
  updateProfile,
  type Invitation,
  type RoomInfo,
  type Session,
  type UserProfile,
} from '@/lib/api'

interface ProfileScreenProps {
  session: Session
  onUserUpdated: (user: UserProfile) => void
  onJoin: (room: RoomInfo) => void
  onHome: () => void
  onProfile: () => void
  onLogout: () => void
}

const nicknamePattern = /^[A-Za-z0-9_]{3,32}$/

export function ProfileScreen({ session, onUserUpdated, onJoin, onHome, onProfile, onLogout }: ProfileScreenProps) {
  const [displayName, setDisplayName] = useState(session.user.display_name)
  const [nickname, setNickname] = useState(session.user.nickname)
  const [saving, setSaving] = useState(false)
  const [saveMessage, setSaveMessage] = useState('')
  const [profileError, setProfileError] = useState('')
  const [invitations, setInvitations] = useState<Invitation[]>([])
  const [invitationsLoading, setInvitationsLoading] = useState(true)
  const [invitationsError, setInvitationsError] = useState('')
  const [joiningId, setJoiningId] = useState<string | null>(null)

  const refreshInvitations = useCallback(async () => {
    setInvitationsLoading(true)
    setInvitationsError('')
    try {
      const response = await listInvitations(session.token)
      setInvitations(response)
    } catch (reason) {
      setInvitationsError(reason instanceof Error ? reason.message : 'Не удалось загрузить приглашения')
    } finally {
      setInvitationsLoading(false)
    }
  }, [session.token])

  useEffect(() => { void refreshInvitations() }, [refreshInvitations])

  async function saveProfile(event: FormEvent) {
    event.preventDefault()
    const nextDisplayName = displayName.trim()
    if (!nextDisplayName) {
      setProfileError('Введите отображаемое имя.')
      return
    }
    if (!nicknamePattern.test(nickname)) {
      setProfileError('Никнейм должен содержать 3–32 латинские буквы, цифры или символ подчёркивания.')
      return
    }
    setSaving(true)
    setProfileError('')
    setSaveMessage('')
    try {
      const user = await updateProfile(session.token, nextDisplayName, nickname)
      onUserUpdated(user)
      setDisplayName(user.display_name)
      setNickname(user.nickname)
      setSaveMessage('Профиль сохранён.')
    } catch (reason) {
      if (reason instanceof ApiError && reason.status === 409) {
        setProfileError('Этот никнейм уже занят. Выберите другой.')
      } else {
        setProfileError(reason instanceof Error ? reason.message : 'Не удалось сохранить профиль')
      }
    } finally {
      setSaving(false)
    }
  }

  async function acceptInvitation(invitation: Invitation) {
    const invitationId = invitation.id || invitation.room.id
    setJoiningId(invitationId)
    setInvitationsError('')
    try {
      const room = await joinRoom(session.token, invitation.room.id)
      onJoin(room || invitation.room)
    } catch (reason) {
      setInvitationsError(reason instanceof Error ? reason.message : 'Не удалось войти по приглашению')
    } finally {
      setJoiningId(null)
    }
  }

  return (
    <main className="profile-page">
      <AccountHeader user={session.user} onHome={onHome} onProfile={onProfile} onLogout={onLogout} profileActive />
      <div className="profile-content">
        <section className="profile-heading">
          <span className="section-kicker"><UserRound size={15} /> ЛИЧНЫЙ КАБИНЕТ</span>
          <h1>Ваш профиль</h1>
          <p>Имя и никнейм видны музыкантам. По никнейму владельцы комнат смогут вас приглашать.</p>
        </section>

        <div className="profile-grid">
          <section className="profile-panel" aria-labelledby="profile-form-title">
            <div className="profile-identity">
              <UserAvatar user={{ ...session.user, display_name: displayName || session.user.display_name }} className="profile-avatar" />
              <div><h2 id="profile-form-title">{session.user.display_name}</h2><p>@{session.user.nickname}</p></div>
            </div>
            <dl className="profile-meta">
              <div><dt>Логин</dt><dd>{session.user.username}</dd></div>
              <div><dt>Способ входа</dt><dd>{session.user.provider}</dd></div>
            </dl>
            <form className="profile-form" onSubmit={saveProfile} noValidate>
              <label>Отображаемое имя
                <input value={displayName} onChange={(event) => { setDisplayName(event.target.value); setSaveMessage('') }} maxLength={64} required disabled={saving} />
              </label>
              <label>Никнейм
                <span className="nickname-field"><AtSign size={18} aria-hidden="true" /><input aria-label="Никнейм" value={nickname} onChange={(event) => { setNickname(event.target.value.replace(/@/g, '')); setSaveMessage('') }} pattern="[A-Za-z0-9_]{3,32}" minLength={3} maxLength={32} autoCapitalize="none" autoCorrect="off" spellCheck={false} required disabled={saving} /></span>
                <small className="field-hint">3–32 символа: латинские буквы, цифры и _. Без @.</small>
              </label>
              {profileError && <div className="form-message error" role="alert">{profileError}</div>}
              {saveMessage && <div className="form-message success" role="status"><Check size={16} />{saveMessage}</div>}
              <button type="submit" className="button button-primary" disabled={saving || !displayName.trim() || !nicknamePattern.test(nickname)}>
                <Save size={18} />{saving ? 'Сохраняем…' : 'Сохранить изменения'}
              </button>
            </form>
          </section>

          <section className="invitations-panel" aria-labelledby="invitations-title">
            <div className="section-title-row">
              <h2 id="invitations-title">Приглашения</h2>
              <button type="button" className="icon-button" onClick={() => void refreshInvitations()} disabled={invitationsLoading} aria-label="Обновить приглашения" title="Обновить"><RefreshCw size={18} className={invitationsLoading ? 'spin' : ''} /></button>
            </div>
            {invitationsError && <div className="form-message error" role="alert">{invitationsError}</div>}
            {invitationsLoading && invitations.length === 0 ? (
              <div className="invitations-empty" role="status"><RefreshCw size={26} className="spin" /><p>Загружаем приглашения…</p></div>
            ) : invitations.length === 0 ? (
              <div className="invitations-empty"><Inbox size={32} /><h3>Приглашений пока нет</h3><p>Когда владелец комнаты укажет ваш @никнейм, здесь появится кнопка входа.</p></div>
            ) : (
              <div className="invitation-list">
                {invitations.map((invitation) => {
                  const id = invitation.id || invitation.room.id
                  const pending = invitation.status === 'invited'
                  return (
                    <article className="invitation-card" key={id}>
                      <div><h3>{invitation.room.name}</h3><p>{invitation.room.participants} из {invitation.room.max_participants} участников</p></div>
                      <span className={`invitation-status ${pending ? 'pending' : ''}`}>{pending ? 'Новое' : 'Участник'}</span>
                      {pending && <button type="button" className="button button-secondary" onClick={() => void acceptInvitation(invitation)} disabled={joiningId !== null}>{joiningId === id ? 'Входим…' : 'Войти'}<ArrowRight size={17} /></button>}
                    </article>
                  )
                })}
              </div>
            )}
          </section>
        </div>
      </div>
    </main>
  )
}
