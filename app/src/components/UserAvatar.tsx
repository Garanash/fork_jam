import { Avatar, AvatarFallback, AvatarImage } from '@/components/ui/avatar'
import type { UserProfile } from '@/lib/api'

interface UserAvatarProps {
  user: Pick<UserProfile, 'display_name' | 'avatar_url'>
  className?: string
}

export function UserAvatar({ user, className = '' }: UserAvatarProps) {
  const initials = user.display_name
    .trim()
    .split(/\s+/)
    .slice(0, 2)
    .map((part) => part[0]?.toUpperCase())
    .join('') || '?'

  return (
    <Avatar className={`avatar ${className}`}>
      {user.avatar_url && <AvatarImage src={user.avatar_url} alt="" />}
      <AvatarFallback delayMs={0}>{initials}</AvatarFallback>
    </Avatar>
  )
}
