import { useState } from 'react'
import type { FormEvent } from 'react'
import { ArrowRight, LockKeyhole, Music2 } from 'lucide-react'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
import { ApiError, joinRoom, type RoomInfo } from '@/lib/api'

interface JoinRoomDialogProps {
  room: RoomInfo
  token: string
  onJoined: (room: RoomInfo) => void
  onCancel: () => void
}

export function JoinRoomDialog({ room, token, onJoined, onCancel }: JoinRoomDialogProps) {
  const [password, setPassword] = useState('')
  const [joining, setJoining] = useState(false)
  const [error, setError] = useState('')

  async function submit(event: FormEvent) {
    event.preventDefault()
    setJoining(true)
    setError('')
    try {
      const joined = await joinRoom(token, room.id, room.password_protected ? password : undefined)
      onJoined(joined || room)
    } catch (reason) {
      if (reason instanceof ApiError && (reason.status === 401 || reason.status === 403)) {
        setError('Неверный пароль. Проверьте его и попробуйте ещё раз.')
      } else {
        setError(reason instanceof Error ? reason.message : 'Не удалось войти в комнату')
      }
    } finally {
      setJoining(false)
    }
  }

  return (
    <Dialog open onOpenChange={(open) => { if (!open && !joining) onCancel() }}>
      <DialogContent
        className="join-dialog"
        showCloseButton={false}
        onEscapeKeyDown={(event) => { if (joining) event.preventDefault() }}
        onPointerDownOutside={(event) => { if (joining) event.preventDefault() }}
      >
        <DialogHeader>
          <div className="dialog-symbol" aria-hidden="true">
            {room.password_protected ? <LockKeyhole size={25} /> : <Music2 size={25} />}
          </div>
          <DialogTitle>Войти в «{room.name}»</DialogTitle>
          <DialogDescription>
            {room.password_protected
              ? 'Это закрытая репетиция. Введите пароль; владельцу и приглашённым он не нужен.'
              : 'Комната открыта. Подтвердите вход, чтобы подключиться к репетиции.'}
          </DialogDescription>
        </DialogHeader>
        <form className="join-form" onSubmit={submit}>
          {room.password_protected && (
            <label>Пароль комнаты
              <input
                type="password"
                value={password}
                onChange={(event) => setPassword(event.target.value)}
                autoComplete="off"
                autoFocus
                disabled={joining}
              />
            </label>
          )}
          {error && <div className="form-message error" role="alert">{error}</div>}
          <div className="dialog-actions">
            <button type="button" className="button button-secondary" onClick={onCancel} disabled={joining}>Отмена</button>
            <button type="submit" className="button button-primary" disabled={joining}>
              {joining ? 'Подключаем…' : 'Войти в репетицию'} {!joining && <ArrowRight size={18} />}
            </button>
          </div>
        </form>
      </DialogContent>
    </Dialog>
  )
}
