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
