"""Публикация STATIC веб-клиента на VPS forkjam.ru с атомарным переключением."""
from datetime import datetime, UTC
from pathlib import Path, PurePosixPath
import sys

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))
from vps import connect, run  # noqa: E402

DIST = ROOT / "app" / "dist"
CADDYFILE = ROOT / "deploy" / "Caddyfile"
REMOTE_ROOT = PurePosixPath("/var/www/forkjam")
REMOTE_CADDYFILE = PurePosixPath("/etc/caddy/Caddyfile")


def checked(client, command: str) -> str:
    code, out, err = run(client, command)
    if code != 0:
        raise RuntimeError(f"Команда завершилась с кодом {code}: {err or out}")
    return out.strip()


def mkdirs(sftp, path: PurePosixPath) -> None:
    current = PurePosixPath("/")
    for part in path.parts[1:]:
        current /= part
        try:
            sftp.stat(str(current))
        except OSError:
            sftp.mkdir(str(current))


def main() -> None:
    if not (DIST / "index.html").is_file():
        raise RuntimeError("Сначала выполните npm run build: отсутствует app/dist/index.html")

    files = []
    total_size = 0
    for path in DIST.rglob("*"):
        if path.is_symlink():
            raise RuntimeError(f"Символические ссылки в dist запрещены: {path}")
        if path.is_file():
            if path.name.startswith(".env") or path.suffix in {".pem", ".key", ".p12"}:
                raise RuntimeError(f"В production dist обнаружен запрещённый файл: {path}")
            files.append(path)
            total_size += path.stat().st_size
    if total_size > 64 * 1024 * 1024:
        raise RuntimeError("STATIC bundle превышает 64 MiB")

    release_id = datetime.now(UTC).strftime("%Y%m%d-%H%M%S")
    release = REMOTE_ROOT / "releases" / release_id
    current = REMOTE_ROOT / "current"
    temporary_caddy = PurePosixPath(f"/tmp/forkjam-Caddyfile-{release_id}")
    backup_caddy = PurePosixPath(f"/etc/caddy/Caddyfile.before-web-{release_id}")
    client = connect()
    activated = False
    previous_target = ""
    try:
        checked(client, f"mkdir -p {release} && cp {REMOTE_CADDYFILE} {backup_caddy}")
        previous_target = run(client, f"readlink -f {current} || true")[1].strip()
        sftp = client.open_sftp()
        try:
            for local in files:
                relative = PurePosixPath(local.relative_to(DIST).as_posix())
                remote = release / relative
                mkdirs(sftp, remote.parent)
                sftp.put(str(local), str(remote))
            sftp.put(str(CADDYFILE), str(temporary_caddy))
        finally:
            sftp.close()

        checked(client, f"caddy validate --config {temporary_caddy} --adapter caddyfile")
        checked(
            client,
            f"set -e; ln -sfn {release} {current}; "
            f"cp {temporary_caddy} {REMOTE_CADDYFILE}; "
            "systemctl reload caddy",
        )
        activated = True
        status = checked(
            client,
            "curl --silent --show-error --output /dev/null --write-out '%{http_code}' https://forkjam.ru/",
        )
        if status != "200":
            raise RuntimeError(f"Публичная главная страница вернула HTTP {status}")
        print(f"Опубликовано: {len(files)} файлов, {total_size / 1024:.1f} KiB")
        print(f"Релиз: {release}")
        print("URL: https://forkjam.ru/")
    except Exception:
        if activated or previous_target is not None:
            restore_current = f"ln -sfn {previous_target} {current}" if previous_target else f"rm -f {current}"
            rollback = (
                f"{restore_current}; cp {backup_caddy} {REMOTE_CADDYFILE}; "
                "systemctl reload caddy"
            )
            run(client, rollback)
        raise
    finally:
        client.close()


if __name__ == "__main__":
    main()
