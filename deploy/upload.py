"""Загрузка файлов на VPS fork_jam и установка systemd-юнита."""
import sys
sys.path.insert(0, r"C:\Users\PC\Documents\Kimi\Workspaces\fork_repetition")
from vps import connect, run

LOCAL = r"C:\Users\PC\Documents\Kimi\Workspaces\fork_repetition"

c = connect()
sftp = c.open_sftp()

run(c, "mkdir -p /opt/forkjam")

files = [
    (r"C:\Users\PC\Documents\Kimi\Workspaces\fork_repetition\jamspace.db", "/opt/forkjam/jamspace.db"),
    (LOCAL + r"\deploy\vps.env", "/opt/forkjam/.env"),
    (LOCAL + r"\deploy\Caddyfile", "/etc/caddy/Caddyfile"),
    (LOCAL + r"\deploy\jam-server.service", "/etc/systemd/system/jam-server.service"),
]
for local, remote in files:
    sftp.put(local, remote)
    print("загружен:", remote)

sftp.close()
code, out, err = run(c, "systemctl daemon-reload && echo unit-ok")
print(out, err)
c.close()
