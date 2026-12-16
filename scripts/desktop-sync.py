#!/usr/bin/env python3
"""Provision one dedicated, private Syncthing folder for Remote Zen.

Run prepare locally, compare the two public IDs on each trusted device and
supply the same ordered roster on stdin to pair and then activate. This tool
never opens an app credential, a login envelope or a device private key.
"""
import copy
import hashlib
import ipaddress
import json
import os
import pathlib
import plistlib
import re
import stat
import subprocess
import sys
import tempfile
import xml.etree.ElementTree as ET

HOME = pathlib.Path.home()
MAC = sys.platform == "darwin"
APP = (HOME / "Library/Containers/no.erlingowe.remotezen/Data/Library/Application Support/RemoteZen"
       if MAC else pathlib.Path(os.getenv("XDG_DATA_HOME", HOME / ".local/share")) / "remote-zen")
ROOT = APP / "sync-v1"
EXCHANGE = ROOT / "exchange"
TRANSPORT = HOME / ".local/state/remote-zen/transport-v1"
BINARY = HOME / ".local/opt/remote-zen-sync/bin/syncthing"
PORT = 22152
FOLDER = "remote-zen-desktop-v1"


def require(ok, message):
    if not ok:
        raise SystemExit(message)


def private_dir(path):
    path.mkdir(mode=0o700, parents=True, exist_ok=True)
    entry = path.lstat()
    require(stat.S_ISDIR(entry.st_mode) and entry.st_uid == os.getuid() and not entry.st_mode & 0o077,
            "Expected a private directory owned by this user")


def write(path, data, *, replace=False):
    if path.is_symlink():
        raise SystemExit("Refusing to follow a symlink")
    if path.exists() and not replace:
        require(path.is_file() and path.read_bytes() == data, "Existing setup differs. Check before changing it.")
        return
    with tempfile.NamedTemporaryFile(dir=path.parent, delete=False) as fp:
        fp.write(data)
        fp.flush()
        os.fsync(fp.fileno())
    os.replace(fp.name, path)


def identity():
    config = ET.parse(TRANSPORT / "config.xml").getroot()
    own = config.find("device").get("id")
    if config.find("folder") is not None:
        # Syncthing can reorder devices on write. The public pin survives.
        own = (TRANSPORT / "device.id").read_text().strip()
    return own


def prepare():
    require(BINARY.is_file() and os.access(BINARY, os.X_OK), "Install a verified Syncthing binary first")
    for path in [ROOT, EXCHANGE, TRANSPORT]:
        private_dir(path)
    if not (TRANSPORT / "config.xml").exists():
        require(not any(TRANSPORT.iterdir()), "Incomplete transport identity. Check the original setup.")
        subprocess.run([str(BINARY), "generate", "--home", str(TRANSPORT), "--no-port-probing"],
                       stdout=subprocess.DEVNULL, check=True)
    sync_id = identity()
    write(TRANSPORT / "device.id", sync_id.encode())
    if MAC and not (ROOT / "device.pub").exists() and not (ROOT / "group.json").exists():
        write(ROOT / "enroll", b"")
    public = (ROOT / "device.pub").read_text().strip() if (ROOT / "device.pub").is_file() else None
    require(public is None or re.fullmatch(r"[a-f0-9]{64}", public), "Invalid public identity")
    print(json.dumps({"sync_id": sync_id, "public_key": public}))


def roster(group=None):
    try:
        if group is None:
            group = json.load(sys.stdin)
        members = group["members"]
        require(group["version"] == 1 and len(members) == 5, "Exactly five devices required")
        fields = {"name", "dns", "public_key", "node_id", "method", "sync_id", "ip"}
        for m in members:
            require(set(m) == fields and all(isinstance(v, str) for v in m.values()), "Invalid roster")
            require(re.fullmatch(r"[a-z0-9-]{1,64}", m["name"]) and
                    re.fullmatch(re.escape(m["name"]) + r"\.[a-z0-9-]+\.ts\.net", m["dns"]) and
                    re.fullmatch(r"[a-zA-Z0-9_-]{1,128}", m["node_id"]) and
                    re.fullmatch(r"[a-f0-9]{64}", m["public_key"]) and int(m["public_key"], 16) and
                    re.fullmatch(r"[A-Z2-7]{7}(-[A-Z2-7]{7}){7}", m["sync_id"]) and
                    ipaddress.ip_address(m["ip"]) in ipaddress.ip_network("100.64.0.0/10") and
                    m["method"] in ("tls-plain", "tls-vnc", "apple"), "Invalid public device data")
        for key in fields - {"method"}:
            require(len({m[key] for m in members}) == 5, "Duplicate identity")
        require(len({m["dns"].split(".", 1)[1] for m in members}) == 1, "Different tailnets")
        me = next(m for m in members if m["sync_id"] == identity())
        require(me["public_key"] == (ROOT / "device.pub").read_text().strip(), "Public key mismatch")
        return members, me
    except (OSError, ValueError, KeyError, TypeError, StopIteration):
        raise SystemExit("Invalid roster or missing enrollment") from None


def set_element(element, key, value):
    child = element.find(key)
    if child is None:
        child = ET.SubElement(element, key)
    child.text = str(value)


def configure(tree, members, me, folder_path):
    # The first member is the sole listener on its private tailnet address.
    # Every other member connects outbound only. No public discovery servers.
    hub = members[0]
    is_hub = me == hub
    adjacent = members if is_hub else [me, hub]
    opts = tree.find("options")
    for key in ("globalAnnounceEnabled", "localAnnounceEnabled", "relaysEnabled", "natEnabled",
                "startBrowser", "crashReportingEnabled", "announceLANAddresses", "upgradeToPreReleases"):
        set_element(opts, key, "false")
    for key, value in (("autoUpgradeIntervalH", 0), ("urAccepted", -1), ("reconnectionIntervalS", 10),
                       ("stunKeepaliveStartS", 0), ("stunKeepaliveMinS", 0)):
        set_element(opts, key, value)
    for elem in opts.findall("listenAddress"):
        opts.remove(elem)
    endpoint = "tcp://{}:{}".format(hub["ip"], PORT)
    set_element(opts, "listenAddress", endpoint if is_hub else "tcp://127.0.0.1:0")
    tree.find("gui").set("enabled", "false")
    require(tree.find("folder") is None and len(tree.findall("device")) == 1, "Expected a new private transport")
    tree.remove(tree.find("device"))
    folder = copy.deepcopy(tree.find("defaults/folder"))
    folder.attrib.update(id=FOLDER, label="Remote Zen", path=str(folder_path), type="sendreceive",
                         fsWatcherEnabled="true", fsWatcherDelayS="1", rescanIntervalS="60", ignorePerms="true")
    for child in folder.findall("device"):
        folder.remove(child)
    for m in adjacent:
        dev = copy.deepcopy(tree.find("defaults/device"))
        dev.attrib.update(id=m["sync_id"], name=m["name"], introducer="false")
        set_element(dev, "address", endpoint if m == hub and not is_hub else "dynamic")
        set_element(dev, "autoAcceptFolders", "false")
        if m != me:
            set_element(dev, "allowedNetwork", m["ip"] + "/32")
        tree.append(dev)
        ET.SubElement(folder, "device", id=m["sync_id"])
    tree.insert(0, folder)
    return ET.tostring(tree, encoding="utf-8", xml_declaration=True)


def phone_fingerprint(original, phone, members):
    fields = {"version", "phone_key", "relay_key", "phone_node", "phone_ip", "hub_ip"}
    require(isinstance(phone, dict) and set(phone) == fields and phone["version"] == 2,
            "Expected one paired phone")
    keys = [m["public_key"] for m in members] + [phone["phone_key"], phone["relay_key"]]
    require(all(isinstance(key, str) and re.fullmatch("[0-9a-f]{64}", key) and int(key, 16) for key in keys)
            and len(set(keys)) == 7, "Expected separate device and transport identities")
    require(isinstance(phone["phone_node"], str) and re.fullmatch(r"[a-zA-Z0-9_-]{1,128}", phone["phone_node"])
            and phone["phone_node"] not in {m["node_id"] for m in members}, "Invalid mobile identity")
    try:
        require(isinstance(phone["phone_ip"], str) and
                ipaddress.ip_address(phone["phone_ip"]) in ipaddress.ip_network("100.64.0.0/10")
                and phone["hub_ip"] == members[0]["ip"]
                and phone["phone_ip"] not in {m["ip"] for m in members}, "Unexpected relay or phone address")
    except ValueError:
        raise SystemExit("Invalid phone address") from None
    context = ":".join(["v2", original, phone["phone_key"], phone["relay_key"], phone["phone_node"],
                        phone["phone_ip"], phone["hub_ip"]])
    return hashlib.sha256(context.encode()).hexdigest()


def allowlist(members, me, phone=None):
    # Field order matches the Rust Group / Member serialization. List only
    # the exact slots used by this device. The hub forwards all envelopes.
    public = [{k: m[k] for k in ("name", "dns", "node_id", "public_key", "method")} for m in members]
    group = json.dumps({"version": 1, "members": public}, separators=(",", ":"))
    digest = hashlib.sha256(group.encode()).hexdigest()
    slots = []
    participants = members
    if phone is not None:
        # Keep the complete original group intact for a local rollback.
        slots = allowlist(members, me).decode().splitlines()[:-1]
        digest = phone_fingerprint(digest, phone, members)
        participants = [*members, phone]
    for m in members:
        scope = hashlib.sha256(("node:" + m["node_id"] + ":5900").encode()).hexdigest()
        for src, sender in enumerate(participants):
            for dst, recipient in enumerate(participants):
                if sender == recipient or me not in (members[0], sender, recipient):
                    continue
                aad = f"v1:{digest}:exchange:{scope}:{src}:{dst}"
                slots.append("!/" + hashlib.sha256(aad.encode()).hexdigest() + ".rz")
        # Reserved for a one-time, random, non-credential transfer check.
        if phone is None:
            slots.append("!/probe-" + m["name"] + ".rz")
    return ("\n".join(slots) + "\n**\n").encode()


def pair_phone(activate):
    for directory in (ROOT, EXCHANGE, TRANSPORT):
        private_dir(directory)
    try:
        data = json.load(sys.stdin)
        phone = data.pop("phone")
        require(set(data) == {"version", "members"}, "Unexpected pairing input")
        members, me = roster(data)
        pin = hashlib.sha256(json.dumps(members, sort_keys=True).encode()).hexdigest().encode()
        require((TRANSPORT / "roster.sha256").read_bytes() == pin, "Desktop group mismatch")
        expected = [{k: v for k, v in m.items() if k not in {"ip", "sync_id"}} for m in members]
        require(json.loads((ROOT / "group.json").read_text()) == {"version": 1, "members": expected},
                "The original desktop group must remain unchanged")
        old = allowlist(members, me)
        new = allowlist(members, me, phone)
        if me == members[0]:
            relay = TRANSPORT.parent / "mobile-relay"
            require((relay / "transport.pub").read_text() == phone["relay_key"], "Unrecognized relay")
        rules = EXCHANGE / ".stignore"
        require(not rules.is_symlink() and rules.read_bytes() in (old, new), "Review existing transfer rules first")
        public = json.dumps(phone, sort_keys=True).encode()
        staged = TRANSPORT / "phone-public.json"
        if not activate:
            if not (ROOT / "paired-phone.json").exists():
                health = json.loads((ROOT / "status.json").read_text())
                require(health["checked"] > 0 and not health["errors"] and not health["conflicts"],
                        "Check existing desktop sync errors or conflicts before enrollment")
            write(staged, public)
            write(TRANSPORT / "desktop-only.stignore", old)
            write(rules, new, replace=True)
            print("Prepared paired transport slots")
            return
        require(staged.read_bytes() == public and rules.read_bytes() == new, "Stage mobile transport first")
        write(ROOT / "paired-phone.json", public)
        print("Activated the pinned phone on this desktop")
    except (OSError, ValueError, KeyError, TypeError, AttributeError):
        raise SystemExit("Invalid or incomplete phone setup") from None


def service():
    args = [str(BINARY), "serve", "--home", str(TRANSPORT), "--no-browser",
            "--no-restart", "--no-upgrade", "--log-level=WARN"]
    if MAC:
        path = HOME / "Library/LaunchAgents/no.remotezen.desktop-sync.plist"
        path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
        write(path, plistlib.dumps({"Label": "no.remotezen.desktop-sync", "ProgramArguments": args,
                                    "RunAtLoad": True, "KeepAlive": True, "Umask": 0o077,
                                    "ThrottleInterval": 30, "ProcessType": "Background"}))
    else:
        path = HOME / ".config/systemd/user/remote-zen-sync.service"
        path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
        write(path, ("""[Unit]
Description=Remote Zen encrypted desktop login transport
After=network-online.target

[Service]
ExecStart=%h/.local/opt/remote-zen-sync/bin/syncthing serve --home %h/.local/state/remote-zen/transport-v1 --no-browser --no-restart --no-upgrade --log-level=WARN
Restart=on-failure
RestartSec=20
UMask=0077
NoNewPrivileges=yes
RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6 AF_NETLINK
LockPersonality=yes
LimitCORE=0

[Install]
WantedBy=default.target
""").encode())


def pair_or_activate(activate):
    for directory in (ROOT, EXCHANGE, TRANSPORT):
        private_dir(directory)
    members, me = roster()
    fingerprint = hashlib.sha256(json.dumps(members, sort_keys=True).encode()).hexdigest().encode()
    pin = TRANSPORT / "roster.sha256"
    if activate:
        require(pin.is_file() and pin.read_bytes() == fingerprint, "Transport pairing mismatch")
        public = [{k: v for k, v in m.items() if k not in {"sync_id", "ip"}} for m in members]
        write(ROOT / "group.json", json.dumps({"version": 1, "members": public}, sort_keys=True).encode())
        (ROOT / "enroll").unlink(missing_ok=True)
        print("Enabled this computer for the paired group")
        return
    if pin.exists():
        require(pin.read_bytes() == fingerprint, "A different group is already paired")
        service()
        return
    require(not any(EXCHANGE.iterdir()), "Start with an empty dedicated exchange folder")
    config = TRANSPORT / "config.xml"
    generated = configure(ET.parse(config).getroot(), members, me, EXCHANGE)
    private_dir(EXCHANGE / ".stfolder")
    write(EXCHANGE / ".stignore", allowlist(members, me))
    write(config, generated, replace=True)
    write(pin, fingerprint)
    service()
    print("Transport paired. Verify encrypted transport before activation.")


if __name__ == "__main__":
    os.umask(0o077)
    require(len(sys.argv) == 2 and sys.argv[1] in ("prepare", "pair", "activate", "stage-phone", "activate-phone"),
            "Usage: desktop-sync.py prepare | pair | activate | stage-phone | activate-phone")
    if sys.argv[1] == "prepare":
        prepare()
    elif sys.argv[1] in ("stage-phone", "activate-phone"):
        pair_phone(sys.argv[1] == "activate-phone")
    else:
        pair_or_activate(sys.argv[1] == "activate")
