"""Exercise the release planner with real, isolated Git history."""

import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest

import version


class ReleaseTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        root = Path(tmp.name)
        for name in (*version.FILES, "scripts/version.py"):
            (root / name).parent.mkdir(exist_ok=True)
            shutil.copyfile(name, root / name)
        self.addCleanup(os.chdir, Path.cwd())
        os.chdir(root)
        version.git("init", "-q", "-b", "main")
        version.git("config", "user.name", "Test")
        version.git("config", "user.email", "test@example.org")
        version.git("config", "commit.gpgsign", "false")
        version.git("add", ".")
        version.git("commit", "-qm", "feat: enable automated versions")

    def test_batch_and_retry(self):
        start = version.current()
        first = version.bump(start, "feat: enable automated versions")
        self.assertEqual(version.planned(start), first)
        version.git("commit", "--allow-empty", "-qm", "Fix a bug")
        target = version.planned(start)
        self.assertEqual(target, version.bump(first, "fix: bug"))
        version.write(start, target)
        self.assertEqual(version.current(), target)
        version.git("commit", "-qam", f"chore(release): v{target}",
                    "--author=github-actions[bot] <41898282+github-actions[bot]@users.noreply.github.com>")
        self.assertEqual(version.planned(target), target)
        version.git("commit", "--allow-empty", "-qm", "feat(cli)!: replace command")
        self.assertEqual(version.planned(target), version.bump(target, "fix!: break"))

    def test_docs_only_and_mixed_pushes(self):
        start = version.current()
        version.git("commit", "--allow-empty", "-qm", f"chore(release): v{start}",
                    "--author=github-actions[bot] <41898282+github-actions[bot]@users.noreply.github.com>")
        for subject in ("docs: add README", "docs(cli): correct example"):
            version.git("commit", "--allow-empty", "-qm", subject)
        result = subprocess.check_output([sys.executable, "scripts/version.py", "apply"], text=True)
        self.assertEqual(result.strip(), start)
        self.assertEqual(version.git("status", "--porcelain"), "")
        for subject in ("fix: handle timeout", "docs: update README"):
            version.git("commit", "--allow-empty", "-qm", subject)
        self.assertEqual(version.planned(start), version.bump(start, "fix: handle timeout"))

    def test_merge_counts_once(self):
        start = version.current()
        version.git("switch", "-qc", "feature")
        version.git("commit", "-qm", "fix!: internal work", "--allow-empty")
        version.git("switch", "-q", "main")
        version.git("merge", "--no-ff", "-qm", "Merge pull request #2\n\nfeat(ui): panel", "feature")
        self.assertEqual(version.planned(start), version.bump(version.bump(start, "feat: a"), "feat: b"))

    def test_conventions(self):
        for message, expected in [
            ("docs: fix example", "1.2.3"),
            ("docs(cli): add examples", "1.2.3"),
            ("docs!: rewrite guide", "1.2.3"),
            ("docs: describe changes\n\nBREAKING CHANGE: old syntax", "1.2.3"),
            ("Merge pull request #3\n\ndocs(api): update guide", "1.2.3"),
            ("fix: correct docs: link", "1.2.4"),
            ("docsify: update renderer", "1.2.4"),
            ("fix(cli): handle missing home", "1.2.4"),
            ("feat(api): extend protocol", "1.3.0"),
            ("feat!: remove option", "2.0.0"),
            ("refactor: new API\n\nBREAKING CHANGE: removed option", "2.0.0"),
        ]:
            self.assertEqual(version.bump("1.2.3", message), expected)

    def test_drift_fails(self):
        path = Path("package.json")
        path.write_text(path.read_text().replace(version.current(), "9999.0.0"))
        with self.assertRaises(SystemExit):
            version.current()


if __name__ == "__main__":
    unittest.main()
