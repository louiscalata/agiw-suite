import json
import unittest

from telemetry_windows_evidence import _fold_windows_journal


class WindowsJournalTests(unittest.TestCase):
    job_id = "mac-0123456789ab"

    def row(self, event, unix, **fields):
        return json.dumps(dict(v=1, id=self.job_id, event=event, unix=unix, **fields)).encode()

    def test_discarded_enqueue_marks_read_incomplete(self):
        lines = [self.row("enqueued", 1)] * 2000
        self.assertTrue(_fold_windows_journal(lines, 3)[2])
        lines.append(self.row("result", 2, status="success"))
        jobs, latest, complete = _fold_windows_journal(lines, 3)
        self.assertEqual(jobs[self.job_id]["state"], "success")
        self.assertEqual(latest, 2)
        self.assertFalse(complete)

    def test_older_invalid_result_never_changes_a_newer_one(self):
        newer = self.row("result", 20, status="cancelled", client="alice", lane="amd", model="gpt-oss-20b")
        for status in ("bogus", None, 7, [], {}, ""):
            with self.subTest(status=status):
                older = self.row("result", 10, status=status, client="bob", lane="bionic", model="qwen3.8-27b")
                jobs, latest, complete = _fold_windows_journal([newer, older], 30)
                job = jobs[self.job_id]
                self.assertEqual(
                    (job["state"], job["settledUnix"], job["client"], job["lane"], job["model"]),
                    ("cancelled", 20, "alice", "fast", "gpt-oss-20b"),
                )
                self.assertEqual((latest, complete), (20, False))

    def test_inferred_lane_follows_the_newest_result_in_either_line_order(self):
        older = self.row("result", 10, status="cancelled", model="gpt-oss-20b")
        newer = self.row("result", 20, status="cancelled", model="qwen3.8-27b")
        for lines in ([older, newer], [newer, older]):
            job = _fold_windows_journal(lines, 30)[0][self.job_id]
            self.assertEqual((job["model"], job["lane"]), ("qwen3.8-27b", "deep"))

    def test_named_lane_is_kept_over_a_later_model(self):
        first = self.row("enqueued", 10, lane="amd", model="gpt-oss-20b")
        later = self.row("result", 20, status="success", model="qwen3.8-27b")
        self.assertEqual(_fold_windows_journal([first, later], 30)[0][self.job_id]["lane"], "fast")

    def test_invalid_result_never_changes_model_client_or_lane(self):
        good = self.row("result", 20, status="cancelled", client="alice", model="gpt-oss-20b")
        for unix in (20, 21):
            with self.subTest(unix=unix):
                bad = self.row("result", unix, status="bogus", client="bob", model="qwen3.8-27b")
                jobs, _, complete = _fold_windows_journal([good, bad], 30)
                job = jobs[self.job_id]
                self.assertEqual((job["model"], job["client"], job["lane"]), ("gpt-oss-20b", "alice", "fast"))
                self.assertFalse(complete)
