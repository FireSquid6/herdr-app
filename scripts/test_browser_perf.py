from pathlib import Path
from types import SimpleNamespace
import unittest
from unittest.mock import patch

from browser_perf import Run


class ViewerTests(unittest.TestCase):
    def test_rejects_viewer_outside_adm(self):
        args = SimpleNamespace(root=["viewer=123"], log=[], adm="owned")
        with patch("browser_perf.call", return_value='[{"pid":456}]'):
            with self.assertRaisesRegex(RuntimeError, "app window in the owned ADM"):
                Run(args, "fixture").verify_viewer()

    def test_rejects_wrong_app_home(self):
        binary = Path("/private/herdr-app")
        args = SimpleNamespace(root=["viewer=123"], log=[], adm="owned",
                               app=binary, terminal=None)
        with (
            patch("browser_perf.call", return_value='[{"pid":123}]'),
            patch("pathlib.Path.readlink", return_value=binary),
            patch("pathlib.Path.read_bytes", return_value=b"HERDR_APP_HOME=/wrong\0"),
            patch.dict("os.environ", {"HERDR_APP_HOME": "/private"}),
        ):
            with self.assertRaisesRegex(RuntimeError, "HERDR_APP_HOME does not match"):
                Run(args, "fixture").verify_viewer()


if __name__ == "__main__":
    unittest.main()
