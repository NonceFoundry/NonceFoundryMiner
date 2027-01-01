from pathlib import Path
import io
import sys
import tarfile
import tempfile
import unittest
import zipfile

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "tools"))
from release_privacy import check, check_bytes, staging


class PrivacyTests(unittest.TestCase):
    def test_paths(self):
        for text in [r"D:\Users\Example Person\.cargo\src", "C:/USERS/test/src",
                     "/home/example/.cargo/src", "/Users/test/project", "/root/build/src",
                     r"C:\\Users\\example\\src", "/mnt/c/Users/test/src"]:
            for encoding in ("utf-8", "utf-16-le", "utf-16-be"):
                with self.subTest(path=text, encoding=encoding), self.assertRaises(ValueError):
                    check_bytes(text.encode(encoding))

    def test_safe_paths(self):
        check_bytes(b"/build/cargo/registry/src/lib.rs\0/build/source/src/main.rs")

    def test_no_replacement(self):
        with tempfile.TemporaryDirectory() as folder:
            dest = Path(folder) / "release.zip"
            dest.write_bytes(b"previous")
            with self.assertRaises(ValueError), staging(dest) as tmp:
                with zipfile.ZipFile(tmp, "w", zipfile.ZIP_DEFLATED) as z:
                    z.writestr("miner.exe", b"prefix\0/home/test/.cargo/lib.rs")
            self.assertEqual(dest.read_bytes(), b"previous")

    def test_compressed_tar(self):
        with tempfile.TemporaryDirectory() as folder:
            dest = Path(folder) / "release.tar.gz"
            with tarfile.open(dest, "w:gz") as z:
                entry = tarfile.TarInfo("miner")
                data = b"/root/local-build/registry/src"
                entry.size = len(data)
                z.addfile(entry, io.BytesIO(data))
            with self.assertRaises(ValueError):
                check(dest)

    def test_archive_name(self):
        with tempfile.TemporaryDirectory() as folder:
            dest = Path(folder) / "release.zip"
            with zipfile.ZipFile(dest, "w") as z:
                z.writestr("Users/test/build/README", b"clean")
            with self.assertRaises(ValueError):
                check(dest)


if __name__ == "__main__":
    unittest.main()
