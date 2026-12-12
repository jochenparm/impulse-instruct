"""Scrub every kind of identifying detail and refuse what must never be posted."""

import os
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
  Port   2 : "Q" (RWe-) [In/Out]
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


def cli(*args, stdin="", cwd=None, env=None):
    return subprocess.run([sys.executable, "-I", str(SCRIPT), *args], input=stdin, capture_output=True, text=True,
                          cwd=cwd, env=env)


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
        refs = ("alice-w/kapellmeister#3 https://github.com/alice-w/kapellmeister/pull/3 alice-w/kapellmeister.git. "
                "git@github.com:alice-w/kapellmeister api.github.com/repos/alice-w/kapellmeister")
        self.check([
            (refs, refs.replace("git@github.com", "<email>")),
            ("output /srv/out/alice-w/kapellmeister/r.txt", "output /srv/out/<user>/kapellmeister/r.txt"),
            ("alice-w/kapellmeister/r.txt and ~/alice-w/kapellmeister",
             "<user>/kapellmeister/r.txt and ~/<user>/kapellmeister"),
            ("https://metrics-github.com/alice-w/board", "https://metrics-github.com/<user>/board"),
            ("/srv/cache/github.com/alice-w/kapellmeister/x", "/srv/cache/github.com/<user>/kapellmeister/x"),
            ("https://mirror.example.org/github.com/alice-w/kapellmeister",
             "https://mirror.example.org/github.com/<user>/kapellmeister"),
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
        self.assertEqual(scrub["seq_clients"](CLIENTS), ["Digitakt", "Elektron Digitakt MIDI 1", "Quuxtone", "QX1", "Q",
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
            ('{"serial": "fict\'ional 7", "port": 2}', '{"serial": "<device>", "port": 2}'),
            ('{"port": 2, "serial": 1234567}', '{"port": 2, "serial": "<device>"}'),
            ('{"serial": "", "port": 2}', '{"serial": "", "port": 2}'),
            ("QX1, Q and MIDI 2", "<device>, <device> and MIDI 2"),
            ("snd-usb-audio, Midi Through Port-0, Kapellmeister", "snd-usb-audio, Midi Through Port-0, Kapellmeister"),
        ])
        words = "the input is in the Output, not Port_3"
        self.assertEqual(run(words, dict(ALICE, devices=["input", "in", "Output", "Port_3"])), words)
        common = ('Client  40 : "Fixture synth" [Kernel]\n' + "".join(
            f'  Port   {n} : "{label}" (RWe-)\n' for n, label in enumerate(["a", "on", "can", "my"])))
        prose = ('A note is on a track. I can play my track now.\n'
                 'Switch recording from "off" to "on". {"monitoring":"on"}\n')
        self.check([
            (prose, prose),
            ('  Port   1 : "on" (RWe-)\n    1 \'on              \'\n 40:1    Fixture synth    on\n',
             '  Port   1 : "<device>" (RWe-)\n    1 \'<device>              \'\n 40:1    <device>    <device>\n'),
            ('output: on, no port "on", Fixture synth:on, the port on the left',
             'output: <device>, no port "<device>", <device>:<device>, the port on the left'),
        ], dict(ALICE, devices=scrub["seq_clients"](common)))
        lint = "  12:34  error  Missing semicolon on my line  semi\n"
        self.check([
            (prose + lint, prose + lint),
            ('no port "my:on", my:on\n 41:0    my                               on\n', 'no port "<device>:<device>", '
             '<device>:<device>\n 41:0    <device>                               <device>\n'),
        ], dict(ALICE, devices=scrub["seq_clients"]('Client  41 : "my" [Kernel]\n  Port   0 : "on" (RWe-)\n')))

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
        code = "clip.js\n  12:34  error  no-console\nnotes[12:34] aplaymidi -p 20:10 duration 03:27\n"
        self.assertEqual(run(code), code)
        self.assertEqual(run(code + "-rw-r--r-- 1 u u 0 2026-12-11 11:58 a\n-rw-r--r-- 1 u u 0 2026-12-11 13:04 b\n"),
                         code + "-rw-r--r-- 1 u u 0 +0.000s a\n-rw-r--r-- 1 u u 0 +3960.000s b\n")
        words = "Track 1 03:27, Marker 1 03:27, channel 1 20:10, v1.2.3 10:42\n"
        self.assertEqual(run(words + "2026-12-11 11:58 a\nmei 12 12:03 b\n"), words + "+0.000s a\nmei 12 +300.000s b\n")
        months = "12 maart 11:58 a\n12. Jän 12:03 b\nSept. 12 12:04 c\nMär 12 12:05 d\n"
        self.assertEqual(run(months),
                         "12 maart +0.000s a\n12. Jän +300.000s b\nSept. 12 +360.000s c\nMär 12 +420.000s d\n")

    def test_twelve_hour_clocks_follow_am_and_pm(self):
        listing = "12/12/2026  11:58 AM  one\n12/12/2026  12:02 PM  two\n12/12/2026   1:04 PM  three\n"
        self.assertEqual(run(listing),
                         "12/12/2026  +0.000s  one\n12/12/2026  +240.000s  two\n12/12/2026   +3960.000s  three\n")
        self.assertEqual(run("2026-12-11 12:30 AM a 2026-12-11 12:30 p.m. b 9:05 AM c"),
                         "+0.000s a +43200.000s b +30900.000s c")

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

    def test_reads_the_global_the_current_and_its_own_repository_identity(self):
        with tempfile.TemporaryDirectory() as folder:
            Path(folder, "author.inc").write_text("[user]\n\tname = Velvet Orrin\n")
            Path(folder, "global").write_text(f"[include]\n\tpath = {Path(folder, 'author.inc')}\n")
            env = dict(os.environ, GIT_CONFIG_GLOBAL=str(Path(folder, "global")), GIT_CONFIG_NOSYSTEM="1")
            for repo, name, email in (("work", "Zebulon Quillfeather", "zquill"), ("tool", "Copperfin Wren", "cwren")):
                for args in (["init", "-q", repo], ["-C", repo, "config", "user.name", name],
                             ["-C", repo, "config", "user.email", email + "@example.org"]):
                    subprocess.run(["git", *args], check=True, capture_output=True, cwd=folder, env=env)
            tool = Path(folder, "tool", "scrub")
            tool.write_bytes(SCRIPT.read_bytes())
            authors = "Zebulon Quillfeather (zquill), Velvet Orrin, Copperfin Wren (cwren)\n"
            done = subprocess.run([sys.executable, "-I", str(tool)], input=authors, capture_output=True, text=True,
                                  cwd=Path(folder, "work"), env=env)
        want = "<name> <name> (<name>), <name> <name>, <name> <name> (<name>)\n"
        self.assertEqual((done.returncode, done.stdout), (0, want))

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
