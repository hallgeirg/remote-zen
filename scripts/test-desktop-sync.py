#!/usr/bin/env python3
"""Offline transport configuration tests, with fake public identities only."""
import hashlib
import importlib.util
import io
import json
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch
import xml.etree.ElementTree as ET

spec = importlib.util.spec_from_file_location("transport", Path(__file__).with_name("desktop-sync.py"))
transport = importlib.util.module_from_spec(spec)
spec.loader.exec_module(transport)


class Transport(unittest.TestCase):
    def setUp(self):
        self.members = [
            dict(name=f"device-{i}", dns=f"device-{i}.demo.ts.net", node_id=f"node-{i}",
                 method="tls-plain", public_key=hashlib.sha256(f"fake-{i}".encode()).hexdigest(),
                 sync_id="-".join(["ABCDE" + str(i + 2) * 2] * 8), ip=f"100.100.1.{i+1}")
            for i in range(5)
        ]

    def test_allowlist_matches_rust_and_excludes_other_recipients(self):
        m = self.members
        hub = transport.allowlist(m, m[0]).decode().splitlines()
        leaf = transport.allowlist(m, m[1]).decode().splitlines()
        self.assertEqual(len(set(hub)), 106)
        self.assertEqual(len(set(leaf)), 46)
        self.assertEqual(hub[0], "!/371be7dc759602c366e8af954a4d686faccdb151f188eed118c2e6a7ba118205.rz")
        self.assertEqual(hub[-1], "**")
        self.assertIn(hub[0], leaf)
        self.assertNotIn(hub[1], leaf)
        self.assertFalse(any("group.json" in s or "device.pub" in s for s in hub))

    def test_listener_and_outbound_pin(self):
        for i in range(5):
            tree = ET.fromstring("""<configuration><device/><gui enabled="true"/>
              <options><listenAddress>default</listenAddress></options>
              <defaults><folder><device/></folder><device/></defaults></configuration>""")
            result = ET.fromstring(transport.configure(tree, self.members, self.members[i], Path("/fixture")))
            self.assertEqual(result.find("gui").get("enabled"), "false")
            self.assertEqual(result.findtext("options/listenAddress"),
                             "tcp://127.0.0.1:0" if i else "tcp://100.100.1.1:22152")
            for key in ("globalAnnounceEnabled", "localAnnounceEnabled", "relaysEnabled", "natEnabled",
                        "startBrowser", "crashReportingEnabled", "announceLANAddresses"):
                self.assertEqual(result.findtext("options/" + key), "false")
            self.assertEqual(len(result.findall("folder")), 1)
            self.assertEqual(len(result.findall("folder/device")), 2 if i else 5)
            for dev in result.findall("device"):
                self.assertEqual(dev.get("introducer"), "false")
                self.assertEqual(dev.findtext("autoAcceptFolders"), "false")
                if dev.get("id") != self.members[i]["sync_id"]:
                    self.assertTrue(dev.findtext("allowedNetwork").endswith("/32"))

    def test_roster_requires_five_distinct_pins_and_refuses_other_networks(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "device.pub").write_text(self.members[0]["public_key"])
            with patch.object(transport, "ROOT", root), patch.object(transport, "identity",
                         return_value=self.members[0]["sync_id"]):
                def load(members):
                    data = json.dumps({"version": 1, "members": members})
                    with patch("sys.stdin", io.StringIO(data)):
                        return transport.roster()
                members, own = load(self.members)
                self.assertEqual(own, members[0])
                for edit in [dict(ip="127.0.0.1"), dict(ip="::ffff:100.64.0.1"),
                             dict(dns="device-4.other.ts.net"), dict(method="vnc"),
                             dict(public_key=self.members[1]["public_key"]), dict(node_id="../escape")]:
                    with self.assertRaises(SystemExit):
                        load(self.members[:4] + [{**self.members[-1], **edit}])
                with self.assertRaises(SystemExit):
                    load(self.members[:4])

    def test_no_replacement_or_symlinks(self):
        with tempfile.TemporaryDirectory() as tmp:
            file = Path(tmp) / "group.json"
            transport.write(file, b"original")
            self.assertEqual(os.stat(file).st_mode & 0o777, 0o600)
            with self.assertRaises(SystemExit):
                transport.write(file, b"replacement")
            link = Path(tmp) / "link"
            link.symlink_to(file)
            with self.assertRaises(SystemExit):
                transport.write(link, b"replaced", replace=True)
            self.assertEqual(file.read_bytes(), b"original")


if __name__ == "__main__":
    unittest.main()
