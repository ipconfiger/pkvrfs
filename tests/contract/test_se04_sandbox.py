"""SE-04 non-root runtime and systemd sandbox contract tests."""
from __future__ import annotations

from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
DEPLOY = ROOT / "deploy"


def test_se04_3_kvcat_unit_sandbox():
    svc = (DEPLOY / "kvcat" / "kvcat.service").read_text(encoding="utf-8")
    for needle in (
        "User=kvs3-kvcat", "Group=kvs3-kvcat", "EnvironmentFile=/etc/kvs3/kvcat.env",
        "Restart=always", "RestartSec=1", "RestartPreventExitStatus=78",
        "TimeoutStopSec=90", "RuntimeDirectory=kvcat", "RuntimeDirectoryPreserve=yes",
        "UMask=0077", "NoNewPrivileges=yes", "CapabilityBoundingSet=",
        "ProtectSystem=strict", "ProtectHome=yes", "PrivateTmp=yes",
        "PrivateDevices=yes", "ProtectClock=yes", "ProtectHostname=yes",
        "ProtectKernelLogs=yes", "ProtectKernelModules=yes", "ProtectKernelTunables=yes",
        "ProtectControlGroups=yes", "ProtectProc=invisible",
        "RestrictAddressFamilies=AF_INET AF_INET6 AF_UNIX",
        "RestrictNamespaces=yes", "RestrictRealtime=yes", "RestrictSUIDSGID=yes",
        "LockPersonality=yes", "MemoryDenyWriteExecute=yes",
        "SystemCallArchitectures=native", "SystemCallFilter=@system-service",
        "SystemCallErrorNumber=EPERM", "IPAddressDeny=any",
        "IPAddressAllow=localhost 10.10.0.0/16", "MemoryHigh=4G", "MemoryMax=6G",
    ):
        assert needle in svc, needle
    assert "EnvironmentFile=-" not in svc


def test_se04_5_rustfs_unit_sandbox_and_credentials_compat():
    svc = (DEPLOY / "rustfs" / "rustfs.service").read_text(encoding="utf-8")
    for needle in (
        "Type=notify", "User=rustfs", "Group=rustfs",
        "LoadCredential=rustfs-access-key:/etc/rustfs/credentials/access-key",
        "LoadCredential=rustfs-secret-key:/etc/rustfs/credentials/secret-key",
        "ExecStartPre=+/usr/local/lib/kvs3/check-credentials.sh files "
        "/etc/rustfs/credentials/access-key /etc/rustfs/credentials/secret-key",
        "NoNewPrivileges=yes", "CapabilityBoundingSet=", "ProtectSystem=strict",
        "ProtectHome=yes", "PrivateTmp=yes", "PrivateDevices=yes", "ProtectClock=yes",
        "ProtectKernelLogs=yes", "ProtectHostname=yes", "ProtectProc=invisible",
        "RestrictAddressFamilies=AF_INET AF_INET6 AF_UNIX AF_NETLINK",
        "RestrictNamespaces=yes", "LockPersonality=yes",
        "SystemCallArchitectures=native", "SystemCallFilter=@system-service",
        "SystemCallErrorNumber=EPERM",
    ):
        assert needle in svc, needle
    assert svc.count("ReadWritePaths=-/mnt/nvme") == 20
    assert "ReadWritePaths=/etc/default/rustfs" not in svc
    assert "ReadWritePaths=-/etc/default/rustfs" not in svc


def test_se04_sysusers_tmpfiles_and_owner_migration():
    sysusers = (DEPLOY / "sysusers.d" / "kvs3.conf").read_text(encoding="utf-8")
    assert "u kvs3-kvcat" in sysusers and "u rustfs" in sysusers
    tmpfiles = (DEPLOY / "tmpfiles.d" / "kvs3.conf").read_text(encoding="utf-8")
    for line in ("/etc/kvs3", "/var/log/kvs3", "/var/lib/kvs3", "/run/kvs3-serve"):
        assert line in tmpfiles
    migrate = (DEPLOY / "rustfs" / "migrate-owner.sh").read_text(encoding="utf-8")
    for needle in ("systemctl stop rustfs.service", "chown -R", "--dry-run",
                   "MAX_SECONDS", "pids+="):
        assert needle in migrate, needle


def test_se04_7_image_non_root_configuration():
    dockerfile = (DEPLOY / "docker" / "Dockerfile").read_text(encoding="utf-8")
    assert "USER 2000:0" in dockerfile
    assert "chown -R 2000:0" in dockerfile
    readme = (DEPLOY / "docker" / "README.md").read_text(encoding="utf-8")
    for needle in ("--user 2000:0", "--cap-drop ALL", "--cap-add SYS_NICE",
                   "no-new-privileges", "assert_image.sh"):
        assert needle in readme, needle


def test_se04_8_shipped_token_and_credential_ownership_matches_runtime_user():
    kvcat_toml = (DEPLOY / "kvcat" / "kvcat.toml").read_text(encoding="utf-8")
    assert "root:root" not in kvcat_toml
    assert "0600" in kvcat_toml and "kvs3-kvcat" in kvcat_toml
    assert "chown kvs3-kvcat:kvs3-kvcat /etc/kvs3/kvcat.token" in kvcat_toml
    assert "EnvironmentFile=-" not in kvcat_toml
    assert "required EnvironmentFile=/etc/kvs3/kvcat.env" in kvcat_toml

    docker_readme = (DEPLOY / "docker" / "README.md").read_text(encoding="utf-8")
    assert "-o 2000 -g 0 creds.json" in docker_readme
    assert "-o 2000 -g 0 kvcat.token" in docker_readme
    assert "root:root 0600" not in docker_readme
    assert "-o root" not in docker_readme

    docs = (ROOT / "docs" / "install-deploy.md").read_text(encoding="utf-8")
    assert "install -m 0600 -o root -g root /path/to/creds.json" not in docs
    assert "chown kvs3-kvcat:kvs3-kvcat /etc/kvs3/kvcat.token" in docs
    assert "属主为运行 kvcat 的 kvs3-kvcat" in docs
    assert "必需：/etc/kvs3/kvcat.env" in docs
    assert "可选：/etc/kvs3/kvcat.env" not in docs

    dockerfile = (DEPLOY / "docker" / "Dockerfile").read_text(encoding="utf-8")
    assert "USER 2000:0" in dockerfile
    assert "chown -R 2000:0" in dockerfile
    svc = (DEPLOY / "kvcat" / "kvcat.service").read_text(encoding="utf-8")
    assert "User=kvs3-kvcat" in svc
    assert "EnvironmentFile=/etc/kvs3/kvcat.env" in svc
