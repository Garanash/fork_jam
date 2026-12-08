import type { ReactNode } from 'react'
import { LogOut } from 'lucide-react'
import { UserAvatar } from '@/components/UserAvatar'
import type { UserProfile } from '@/lib/api'

interface AccountHeaderProps {
  user: UserProfile
  onHome: () => void
  onProfile: () => void
  onLogout: () => void
  context?: ReactNode
  actions?: ReactNode
  profileActive?: boolean
  className?: string
}

export function AccountHeader({
  user,
  onHome,
  onProfile,
  onLogout,
  context,
  actions,
  profileActive = false,
  className = '',
}: AccountHeaderProps) {
  return (
    <header className={`topbar ${className}`}>
      <div className="topbar-brand">
        <button type="button" className="brand-lockup brand-home" onClick={onHome} aria-label="Перейти к комнатам">
          <img src={`${import.meta.env.BASE_URL}emblem.png`} alt="" />
          <span className="brand-word">fork_jam</span>
          <span className="brand-edition">WEB STUDIO</span>
        </button>
      </div>
      {context && <div className="topbar-context">{context}</div>}
      <div className="account-area">
        {actions}
        {profileActive ? (
          <div className="account-name" aria-current="page">
            <UserAvatar user={user} />
            <span className="account-copy"><strong>{user.display_name}</strong><small>@{user.nickname}</small></span>
          </div>
        ) : (
          <button
            type="button"
            className="account-name"
            onClick={onProfile}
            aria-label={`Личный кабинет: ${user.display_name}, @${user.nickname}`}
          >
            <UserAvatar user={user} />
            <span className="account-copy"><strong>{user.display_name}</strong><small>@{user.nickname}</small></span>
          </button>
        )}
        <button type="button" className="icon-button" onClick={onLogout} aria-label="Выйти из аккаунта" title="Выйти">
          <LogOut size={19} />
        </button>
      </div>
    </header>
  )
}
