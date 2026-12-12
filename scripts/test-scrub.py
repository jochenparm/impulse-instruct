"""Scrub every kind of identifying detail and refuse what must never be posted."""

import runpy
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).with_name("scrub")
scrub = runpy.run_path(str(SCRIPT))
REAL = scrub["identity"]()

CARDS = """\
 0 [PCH            ]: HDA-Intel - HDA Intel PCH
                      HDA Intel PCH at 0xf7f00000 irq 31
 1 [S2i2           ]: USB-Audio - Scarlett 2i2 USB
                      Focusrite Scarlett 2i2 USB at usb-0000:00:14.0-2, high speed
"""
CLIENTS = """\
Client   0 : "System" [Kernel Legacy]
  Port   0 : "Timer" (Rwe-) [In/Out]
Client  14 : "Midi Through" [Kernel Legacy]
  Port   0 : "Midi Through Port-0" (RWe-) [In/Out]
Client  20 : "Digitakt" [Kernel]
  Port   0 : "Elektron Digitakt MIDI 1" (RWe-) [In/Out]
Client  24 : "Quuxtone" [Kernel]
  Port   0 : "QX1" (RWe-) [In/Out]
  Port   1 : "MIDI 2" (RWe-) [In/Out]
Client 128 : "rtpmidi alice-laptop" [User Legacy]
  Port   0 : "Network" (RWe-) [In/Out]
Client 129 : "Kapellmeister" [User Legacy]
  Port   0 : "out" (R-e-) [In]
Client 130 : "km_test" [User]
  Port   0 : "km_test port" (R-e-) [In]
Client 131 : "VMPK Output" [User]
  Port   0 : "out" (R-e-) [In]
"""
ALICE = dict(
    homes=["/home/alice"],
    users=["alice"],
    hosts=["alice-laptop.example.org", "alice-laptop"],
    machine_ids=["0123456789abcdef0123456789abcdef"],
    names=["Liddell", "Pleasance"],
    public="alicew/kapellmeister",
    repo="/srv/code/kapellmeister",
    worktrees=["/srv/code/kapellmeister.worktrees/fix-a"],
    devices=scrub["cards"](CARDS) + scrub["seq_clients"](CLIENTS),
)
HASHES = "cdf76749 0123456789abcdef0123456789abcdef01234567 https://github.com/o/r/commit/" + "ab12" * 10
SECRETS = {
    "OpenAI": "key sk-proj-" + "a1B2" * 6,
    "ghp": "ghp_" + "A1b2" * 9,
    "gho": "gho_" + "A1b2" * 9,
    "github_pat": "github_pat_11ABCDEFG0123456789_abc",
    "Bearer": "Authorization: Bearer abc123def456ghi",
    "ANTHROPIC_API_KEY": "ANTHROPIC_API_KEY=sk-ant",
    "OPENAI_API_KEY": "export OPENAI_API_KEY='x'",
    "KAPELLMEISTER_API_TOKEN": "KAPELLMEISTER_API_TOKEN=hunter2",
    "base64": "blob QUJDREVGR0hJSktMTU5PUFFSU1RVVldYWVowMTIzNDU2Nzg5 end",
    "sha256": "digest " + "e3b0c442" * 8,
    "dollar": "this turn cost $0.03",
    "Authorization Bearer": "Authorization: Bearer abcdefghijklmnopqrst",
    "Authorization Basic": "authorization: Basic dXNlcjpzZWNyZXQ=",
    "Authorization token": 'curl -H "Authorization: token abcdefghijklmnop" x',
    "Authorization in JSON": '{"Authorization": "Bearer abcdefghijkl"}',
}
HARMLESS = [
    HASHES,
    "OPENAI_API_KEY=",
    "Authorization: Bearer $KAPELLMEISTER_API_TOKEN",
    'curl -H "Authorization: Bearer ${KAPELLMEISTER_API_TOKEN}"',
    "Authorization: Bearer <token>",
    "the Bearer token goes in a header",
    "three cents, 0.03",
    "docs/ui/design/notes/about/layout/and/colour/plans",
]


def run(text, ident=ALICE):
    return scrub["scrub"](text, ident)


def cli(*args, stdin="", cwd=None):
    return subprocess.run([sys.executable, "-I", str(SCRIPT), *args], input=stdin, capture_output=True, text=True,
                          cwd=cwd)


class Replace(unittest.TestCase):
    def check(self, cases, ident=ALICE):
        for raw, want in cases:
            with self.subTest(raw=raw):
                self.assertEqual(run(raw, ident), want)

    def test_home_directories(self):
        self.check([(h + "/notes/a.txt", "~/notes/a.txt") for h in REAL["homes"]], REAL)
        self.check([
            ("/home/alice/x", "~/x"),
            ("/home/bob/Music/y", "~/Music/y"),
            ("open /Users/carol/z.wav", "open ~/z.wav"),
            ("file:///home/dave/a", "file://~/a"),
        ])

    def test_repository_and_worktree_paths(self):
        self.check([(REAL["repo"] + "/src/main.rs:12:5", "src/main.rs:12:5")]
                   + [(t + "/tests/a.rs", "<worktree>/tests/a.rs") for t in REAL["worktrees"]], REAL)
        self.check([
            ("/srv/code/kapellmeister/src/main.rs:12:5", "src/main.rs:12:5"),
            ("cd /srv/code/kapellmeister && ls", "cd . && ls"),
            ("/srv/code/kapellmeister.worktrees/fix-a/tests/x.rs", "<worktree>/tests/x.rs"),
            ("/home/alice/km.worktrees/other/src/y.rs", "<worktree>/src/y.rs"),
        ])

    def test_user_host_and_machine_id(self):
        real = [(u + " logged in", "<user> logged in") for u in REAL["users"]]
        real += [("on " + h + ":", "on <host>:") for h in REAL["hosts"]]
        real += [("id " + m, "id <machine-id>") for m in REAL["machine_ids"]]
        self.check(real, REAL)
        self.check([
            ("alice@alice-laptop:~$ ls", "<user>@<host>:~$ ls"),
            ("Alice ran it on alice-laptop.example.org", "<user> ran it on <host>"),
            ("alicebob stays", "alicebob stays"),
            ("machine 0123456789abcdef0123456789abcdef", "machine <machine-id>"),
        ])

    def test_real_names(self):
        self.assertEqual(scrub["repository"]("git@github.com:alice-w/kapellmeister.git"), "alice-w/kapellmeister")
        self.assertEqual(scrub["repository"]("https://github.com/alicew/kapellmeister"), "alicew/kapellmeister")
        self.assertEqual(scrub["repository"](""), "")
        full = ["Alice P. Liddell", "alicew", "1234+alicew", "Pleasance-Liddell"]
        self.assertEqual(scrub["name_words"](full), ["1234", "Alice", "Liddell", "Pleasance", "alicew"])
        self.check([("by Pleasance LIDDELL for alicew/kapellmeister", "by <name> <name> for alicew/kapellmeister")])
        here = str(SCRIPT.parent)
        local = [subprocess.run(["git", "-C", here, "config", key], capture_output=True, text=True).stdout
                 for key in ("user.name", "user.email")]
        for word in REAL["names"] + scrub["name_words"]([local[0], local[1].split("@")[0]]):
            with self.subTest("a real name word"):
                self.assertRegex(run(f"by {word}.", REAL), r"^by <[\w-]+>\.$")

    def test_the_public_owner_stays_only_in_repository_references(self):
        ident = dict(ALICE, users=["alice-w"], names=scrub["name_words"](["Alice Liddell", "alice-w"]),
                     public="alice-w/kapellmeister")
        refs = "alice-w/kapellmeister#3 https://github.com/alice-w/kapellmeister/pull/3 alice-w/kapellmeister.git."
        self.check([
            (refs, refs),
            ("Author: alice-w", "Author: <user>"),
            ("Author: Alice", "Author: <name>"),
            ("alice-w pushed to alice-w/kapellmeister", "<user> pushed to alice-w/kapellmeister"),
        ], ident)
        self.assertEqual(scrub["refusals"](refs, ident), [])
        self.assertTrue(scrub["refusals"]("signed alice", ident))
        if REAL["public"]:
            url = f"see https://github.com/{REAL['public']}/pull/1 and {REAL['public']}#2"
            self.assertEqual(run(url, REAL), url)

    def test_private_locations(self):
        self.check([
            ("/srv/code/kapellmeister/.git/hazy-launching-bird/claude-files/pr.md", "<private>/pr.md"),
            ("see .git/hazy-launching-bird/inbox/", "see <private>/inbox"),
            ("/tmp/claude-1000/s/123/scratchpad/out.txt", "<private>/out.txt"),
            ("/tmp/km-accept-x/run/log.txt", "<private>/log.txt"),
            ("/tmp/km-accept-x", "<private>"),
            ("/home/alice/.local/state/kapellmeister/agent.log", "<private>/agent.log"),
            ("/home/alice/.kapellmeister/plugins.json", "<private>/plugins.json"),
        ])

    def test_devices(self):
        self.assertEqual(scrub["seq_clients"](CLIENTS), ["Digitakt", "Elektron Digitakt MIDI 1", "Quuxtone", "QX1",
                                                         "rtpmidi alice-laptop", "Network", "VMPK Output"])
        self.assertIn("Scarlett 2i2 USB", scrub["cards"](CARDS))
        self.check([
            ("hw:CARD=PCH,DEV=0", "hw:CARD=<device>,DEV=0"),
            ("output: Scarlett 2i2 USB", "output: <device>"),
            ("Digitakt MIDI 1 from rtpmidi alice-laptop", "<device> MIDI 1 from <device>"),
            ("to Elektron Digitakt MIDI 1 and Network", "to <device> and <device>"),
            ("Timer, timed out", "Timer, timed out"),
            ("/dev/serial/by-id/usb-FTDI_FT232R_A50285BI-if00-port0", "/dev/serial/by-id/<device>"),
            ("/dev/snd/by-id/usb-Focusrite_Scarlett_Y8ABC123-00 up", "/dev/snd/by-id/<device> up"),
            ("Serial: Y8ABC123", "Serial: <device>"),
            ("ID_SERIAL_SHORT=A50285BI", "ID_SERIAL_SHORT=<device>"),
            ('{"serial": "Q7ZX0042", "port": 3}', '{"serial": "<device>", "port": 3}'),
            ("{'SerialNumber':'QZ 0042'}", "{'SerialNumber':'<device>'}"),
            ("QX1 and MIDI 2", "<device> and MIDI 2"),
            ("snd-usb-audio, Midi Through Port-0, Kapellmeister", "snd-usb-audio, Midi Through Port-0, Kapellmeister"),
        ])

    def test_network(self):
        self.check([
            ("from 192.168.1.20.", "from <ip>."),
            ("host:10.0.0.7", "host:<ip>"),
            ("on 127.0.0.1:8765 and 0.0.0.0 and [::1]:8765", "on 127.0.0.1:8765 and 0.0.0.0 and [::1]:8765"),
            ("fe80::1ff:fe23:4567:890a%wlan0 2001:db8::42", "<ip>%wlan0 <ip>"),
            ("ether aa:bb:cc:dd:ee:ff", "ether <mac>"),
            ("bob@example.org 12345+alice@users.noreply.github.com", "<email> <email>"),
            ("std::fs::read in 0.9.18", "std::fs::read in 0.9.18"),
        ])

    def test_processes_and_displays(self):
        self.check([
            ("km-host pid 4321 exited", "km-host pid <pid> exited"),
            ("PID 77, pid=1234", "PID <pid>, pid=<pid>"),
            ("kapellmeister[12345]: started", "kapellmeister[<pid>]: started"),
            ("DISPLAY=:99 Xvfb :99 -screen 0", "DISPLAY=:<n> Xvfb :<n> -screen 0"),
            ("xdotool -display :42 key", "xdotool -display :<n> key"),
        ])

    def test_times_become_offsets_from_the_first(self):
        raw = ("10:00:00 start\n10:00:12.345 next\non 2026-12-12 only\n"
               "2026-12-12T10:01:00Z iso\nstamp 20261212T100200Z\nbounce 20261212-100300\n")
        want = ("+0.000s start\n+12.345s next\non 2026-12-12 only\n"
                "+60.000s iso\nstamp +120.000s\nbounce +180.000s\n")
        self.assertEqual(run(raw), want)
        self.assertEqual(run("2026-12-12T23:59:59Z a 2026-12-13T00:00:01.5Z b 2026-12-13T01:00:02+01:00"),
                         "+0.000s a +2.500s b +3.000s")
        self.assertEqual(run("10:00:00 a 2026-12-12T10:00:05+01:00 b"), "+0.000s a +5.000s b")

    def test_minute_clock_times_become_offsets(self):
        listing = ("-rw-r--r-- 1 u u 4096 Dec 12 10:42 a.log\n"
                   "-rw-r--r-- 1 u u 4096 2026-12-12 10:44 b.log\n")
        self.assertEqual(run(listing),
                         "-rw-r--r-- 1 u u 4096 Dec 12 +0.000s a.log\n-rw-r--r-- 1 u u 4096 +120.000s b.log\n")
        self.assertEqual(run("src/a.rs:12:34 took 00:01.25 at 9:05"), "src/a.rs:12:34 took 00:01.25 at 9:05")

    def test_hashes_stay(self):
        self.assertEqual(run(HASHES), HASHES)
        self.assertEqual(scrub["refusals"](HASHES, ALICE), [])

    def test_idempotent(self):
        everything = "\n".join([
            "/home/alice/x /srv/code/kapellmeister/src/a.rs /srv/code/kapellmeister.worktrees/fix-a/b",
            "alice on alice-laptop 0123456789abcdef0123456789abcdef /tmp/claude-1/s/c.txt",
            "hw:CARD=PCH Serial: X1 /dev/serial/by-id/usb-A_1 192.168.0.1 fe80::1 aa:bb:cc:dd:ee:ff a@b.org",
            "pid 12 x[34]: DISPLAY=:9 10:00:00 2026-12-12T10:00:01Z", HASHES,
        ])
        for ident in ALICE, dict(ALICE, users=["ip"], hosts=["device"]):
            once = run(everything, ident)
            self.assertEqual(run(once, ident), once)
        real = f"{REAL['homes'][0] if REAL['homes'] else '~'}/a {REAL['repo']}/b 09:00:00 09:00:01"
        once = run(real, REAL)
        self.assertEqual(run(once, REAL), once)


class Refuse(unittest.TestCase):
    def test_each_secret_is_refused_after_scrubbing(self):
        for name, raw in SECRETS.items():
            with self.subTest(name):
                self.assertTrue(scrub["refusals"](run(raw), ALICE))

    def test_identity_left_behind_is_refused(self):
        cases = [("/home/alice/x", "the home directory"), ("hi alice", "the user name"),
                 ("on ALICE-LAPTOP", "the host name"), ("signed liddell", "a real name")]
        cases += [(home + "/x", "the home directory") for home in REAL["homes"]]
        for raw, why in cases:
            with self.subTest(raw):
                self.assertIn((1, why), scrub["refusals"](raw, dict(ALICE, homes=ALICE["homes"] + REAL["homes"])))

    def test_harmless_text_passes(self):
        for raw in HARMLESS:
            with self.subTest(raw):
                self.assertEqual(scrub["refusals"](run(raw), ALICE), [])


class CommandLine(unittest.TestCase):
    def test_scrubs_standard_input(self):
        home = REAL["homes"][0] if REAL["homes"] else "/home/someone"
        done = cli(stdin=f"{home}/a.log from 192.168.4.4\n")
        self.assertEqual((done.returncode, done.stdout), (0, "~/a.log from <ip>\n"))

    def test_refuses_with_nothing_on_stdout(self):
        done = cli(stdin="ok\nthis cost $0.03\n")
        self.assertEqual((done.returncode, done.stdout), (2, ""))
        self.assertIn("line 2: a dollar amount", done.stderr)

    def test_check(self):
        done = cli("--check", stdin="fine\n")
        self.assertEqual((done.returncode, done.stdout), (0, ""))
        self.assertEqual(cli("--check", stdin=SECRETS["ghp"]).returncode, 2)

    def test_refuses_an_authorization_header(self):
        for raw in (SECRETS["Authorization Basic"], SECRETS["Authorization token"]):
            with self.subTest(raw):
                self.assertEqual((cli(stdin=raw).returncode, cli(stdin=raw).stdout), (2, ""))
                self.assertEqual(cli("--check", stdin=raw).returncode, 2)

    def test_reads_the_repository_identity(self):
        with tempfile.TemporaryDirectory() as folder:
            for args in (["init", "-q"], ["config", "user.name", "Zebulon Quillfeather"],
                         ["config", "user.email", "zquill@example.org"]):
                subprocess.run(["git", "-C", folder, *args], check=True, capture_output=True)
            done = cli(stdin="Author: Zebulon Quillfeather (zquill)\n", cwd=folder)
        self.assertEqual((done.returncode, done.stdout), (0, "Author: <name> <name> (<name>)\n"))

    def test_read_errors_name_no_path(self):
        with tempfile.TemporaryDirectory() as folder:
            done = cli(str(Path(folder, "private-notes.log")))
        self.assertEqual(done.stdout, "")
        self.assertNotEqual(done.returncode, 0)
        self.assertIn("scrub:", done.stderr)
        self.assertNotIn(folder, done.stderr)
        self.assertNotIn("private-notes", done.stderr)

    def test_trim_and_files(self):
        with tempfile.TemporaryDirectory() as folder:
            log = Path(folder, "log.txt")
            log.write_text("one $0.01\ntwo\nthree\nfour\nfive 192.168.1.1\n")
            done = cli("--trim", "2", str(log))
        self.assertEqual((done.returncode, done.stdout), (0, "four\nfive <ip>\n"))


if __name__ == "__main__":
    unittest.main()
