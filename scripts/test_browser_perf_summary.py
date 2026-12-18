import unittest

from browser_perf_summary import distribution, frame_stats, process_changes


class BrowserPerfSummaryTests(unittest.TestCase):
    def test_paint_deduplication(self):
        stats = frame_stats("""
browser-perf pid=1 at_us=1 stage=gpui_paint elapsed_us=1 image=ImageId(3) ok=0
browser-perf pid=1 at_us=2 stage=gpui_paint elapsed_us=2 image=ImageId(3) ok=1
browser-perf pid=1 at_us=3 stage=gpui_paint elapsed_us=3 image=ImageId(3) ok=1
browser-perf pid=2 at_us=4 stage=gpui_paint elapsed_us=4 image=ImageId(3) ok=1
browser-perf pid=1 at_us=5 stage=gpui_paint elapsed_us=5 image=ImageId(4) ok=1
browser-perf pid=1 at_us=6 stage=exchange elapsed_us=6 base64_bytes=300 ok=1
browser-perf pid=1 at_us=7 stage=exchange elapsed_us=7 base64_bytes=0 ok=1
browser-perf pid=1 at_us=8 stage=copy elapsed_us=bytes=32 15
""")
        self.assertEqual(stats["elapsed_us"]["gpui_paint"], distribution([2, 4, 5]))
        self.assertEqual(stats["first_gpui_paint_gap_us"], distribution([3]))
        self.assertEqual(stats["totals"]["exchange_frame_base64_bytes"], 300)
        self.assertEqual(stats["elapsed_us"]["exchange_no_frame"], distribution([7]))
        self.assertEqual(stats["totals"]["malformed_records"], 1)

    def test_pid_reuse(self):
        stats = process_changes([
            {"monotonic_ns": 0, "tick_hz": 100,
             "processes": {"worker": {"10:1": [0, 50], "11:1": [115, 20]}}},
            {"monotonic_ns": 2_000_000_000, "tick_hz": 100,
             "processes": {"worker": {"10:1": [120, 60], "11:2": [5, 10]}}},
        ])
        self.assertEqual(stats["worker"]["cpu_cores_lower_bound"], 0.6)
        self.assertEqual(stats["worker"]["pss_kib"], distribution([70, 70]))


if __name__ == "__main__":
    unittest.main()
