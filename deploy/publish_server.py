"""Сборка и атомарная публикация Linux jam-server на VPS forkjam.ru."""
from datetime import datetime, UTC
from pathlib import Path, PurePosixPath
import sys
import tarfile
import tempfile
import time

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))
from vps import connect, run  # noqa: E402

REMOTE_ROOT = PurePosixPath("/opt/forkjam")
SOURCE_PATHS = (
    ROOT / "Cargo.toml",
    ROOT / "Cargo.lock",
    ROOT / "crates" / "jam-core",
    ROOT / "crates" / "jam-audio",
    ROOT / "crates" / "jam-client",
    ROOT / "crates" / "jam-server",
)


def checked(client, command: str) -> str:
    code, out, err = run(client, command)
    if code != 0:
        raise RuntimeError(f"Команда завершилась с кодом {code}: {err or out}")
    return out.strip()


def main() -> None:
    for path in SOURCE_PATHS:
        if not path.exists():
            raise RuntimeError(f"Отсутствует исходник: {path}")

    release_id = datetime.now(UTC).strftime("%Y%m%d-%H%M%S")
    build_dir = REMOTE_ROOT / "builds" / release_id
    archive_remote = PurePosixPath(f"/tmp/forkjam-server-{release_id}.tar.gz")
    new_binary = build_dir / "jam-server.new"
    live_binary = REMOTE_ROOT / "jam-server"
    backup_binary = REMOTE_ROOT / "backups" / f"jam-server-{release_id}"
    client = connect()
    replaced = False
    try:
        with tempfile.TemporaryDirectory(prefix="fork-jam-server-") as temp_dir:
            archive = Path(temp_dir) / "server.tar.gz"
            with tarfile.open(archive, "w:gz") as tar:
                for path in SOURCE_PATHS:
                    tar.add(path, arcname=path.relative_to(ROOT).as_posix())
            checked(client, f"mkdir -p {build_dir} {REMOTE_ROOT / 'backups'}")
            sftp = client.open_sftp()
            try:
                sftp.put(str(archive), str(archive_remote))
            finally:
                sftp.close()

        checked(client, f"tar -xzf {archive_remote} -C {build_dir} && rm -f {archive_remote}")
        print("Исходники загружены. Собираю release на VPS…", flush=True)
        # SSH-команда имеет ограниченный таймаут чтения. Сборка идёт автономно,
        # а статус проверяется отдельными короткими командами без потери процесса.
        checked(
            client,
            f"rm -f {build_dir}/build.ok {build_dir}/build.failed; "
            f"(cd {build_dir} && CARGO_BUILD_JOBS=1 CARGO_TARGET_DIR=/opt/forkjam/build-cache "
            f"/root/.cargo/bin/cargo build --release -p jam-server > {build_dir}/build.log 2>&1 && "
            f"cp /opt/forkjam/build-cache/release/jam-server {new_binary} && "
            f"touch {build_dir}/build.ok || touch {build_dir}/build.failed) "
            "</dev/null >/dev/null 2>&1 &",
        )
        for _ in range(120):
            build_status = checked(
                client,
                f"if test -f {build_dir}/build.ok; then echo ok; "
                f"elif test -f {build_dir}/build.failed; then echo failed; else echo running; fi",
            )
            if build_status == "ok":
                break
            if build_status == "failed":
                log = run(client, f"tail -n 60 {build_dir}/build.log")[1]
                raise RuntimeError(f"Сборка на VPS не удалась:\n{log}")
            time.sleep(10)
        else:
            raise RuntimeError("Сборка на VPS не завершилась за 20 минут")
        checked(client, f"cp {live_binary} {backup_binary}")
        checked(
            client,
            f"chmod 755 {new_binary} && mv {new_binary} {live_binary} && systemctl restart jam-server",
        )
        replaced = True
        checked(client, "systemctl is-active --quiet jam-server")
        status = checked(
            client,
            "curl --silent --output /dev/null --write-out '%{http_code}' "
            "-H 'Content-Type: application/json' "
            "-d '{\"username\":\"__healthcheck__\",\"password\":\"invalid\"}' "
            "http://127.0.0.1:8080/auth/login",
        )
        if status != "401":
            raise RuntimeError(f"Новый jam-server отвечает неожиданным HTTP {status}")
        print(f"jam-server опубликован и активен. Резервный бинарник: {backup_binary}")
    except Exception:
        if replaced:
            run(client, f"cp {backup_binary} {live_binary} && systemctl restart jam-server")
        raise
    finally:
        client.close()


if __name__ == "__main__":
    main()
