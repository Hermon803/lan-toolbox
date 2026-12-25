import unittest

import app


class CoreUtilsTest(unittest.TestCase):
    def test_sanitize_filename(self):
        self.assertEqual(app.sanitize_filename("normal_file.txt"), "normal_file.txt")
        self.assertEqual(app.sanitize_filename("测试文档.pdf"), "测试文档.pdf")
        self.assertEqual(app.sanitize_filename("../../evil:name?.exe"), "evil_name_.exe")
        self.assertEqual(app.sanitize_filename("   "), "file")

    def test_parse_version(self):
        self.assertGreater(app.parse_version("v1.0.1"), app.parse_version("1.0.0"))
        self.assertGreater(app.parse_version("v1.2.0"), app.parse_version("v1.1.9"))
        self.assertEqual(app.parse_version("v2.0"), app.parse_version("2.0"))

    def test_ip_priority(self):
        ips = ["198.18.0.1", "2.0.0.1", "172.23.64.1", "10.168.3.110", "192.168.1.20"]
        ordered = sorted(ips, key=app._ip_priority)
        self.assertEqual(ordered[0], "192.168.1.20")
        self.assertEqual(ordered[1], "10.168.3.110")
        self.assertEqual(ordered[2], "172.23.64.1")
        self.assertEqual(ordered[-1], "2.0.0.1")

    def test_qr_svg(self):
        svg = app.make_qr_svg("http://192.168.1.10:8080")
        self.assertIn("<svg", svg)
        self.assertIn("</svg>", svg)

    def test_find_free_port(self):
        port = app.find_free_port(38080)
        self.assertGreaterEqual(port, 38080)


if __name__ == "__main__":
    unittest.main()
