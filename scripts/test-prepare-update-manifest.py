"""Exercise the local release-manifest producer without signing or installing a package."""

from concurrent.futures import ThreadPoolExecutor
import hashlib
import importlib.util
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from zipfile import ZipFile


SCRIPT = Path(__file__).with_name("prepare-update-manifest.py")
NAME = "Navak.Desktop-1.2.3-full.nupkg"
URL = "https://downloads.example.test/" + NAME


class ManifestTest(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.directory = Path(self.temp.name)
        self.out = self.directory / "feed"
        self.write_release()

    def write_release(self, inner_hash=None, version="1.2.3", *, release_version="1.2.3", filename=None):
        filename = filename or f"Navak.Desktop-{release_version.partition('+')[0]}-full.nupkg"
        data = b"fixture file\n"
        correct = hashlib.sha256(data).hexdigest()
        self.inventory = f"{inner_hash or correct}  sample/readme.txt\n".encode()
        package = self.directory / filename
        with ZipFile(package, "w") as archive:
            archive.writestr("Navak.Desktop.nuspec",
                             f"<package><metadata><id>Navak.Desktop</id><version>{version}</version></metadata></package>")
            archive.writestr("lib/app/SHA256SUMS", self.inventory)
            archive.writestr("lib/app/sample/readme.txt", data)
        asset = {"PackageId": "Navak.Desktop", "Version": release_version, "Type": "Full",
                 "FileName": filename, "Size": package.stat().st_size, "SHA256": hashlib.sha256(package.read_bytes()).hexdigest()}
        (self.directory / "releases.win.json").write_text(json.dumps({"Assets": [asset]}), encoding="utf-8")

    def prepare(self, *args):
        return subprocess.run(
            [sys.executable, "-I", "-B", str(SCRIPT), str(self.directory), "--version", "1.2.3",
             "--package-url", URL, "--expires", "2035-02-01T00:00:00Z", "--output-directory", str(self.out), *args],
            capture_output=True, check=False,
        )

    def test_manifest_binds_the_file_and_inventory_and_can_be_retried(self):
        self.assertEqual(self.prepare("--published", "2035-01-01T00:00:00Z").returncode, 0)
        output = self.out / "latest.json"
        original = output.read_bytes()
        result = json.loads(original)
        self.assertEqual(result["files"], [{"name": "SHA256SUMS", "size": len(self.inventory),
                                           "sha256": hashlib.sha256(self.inventory).hexdigest()}])
        self.assertEqual(result["package"]["sha256"], hashlib.sha256((self.directory / NAME).read_bytes()).hexdigest())
        (self.out / "latest.json.minisig").write_bytes(b"existing fixture signature")
        self.assertEqual(self.prepare().returncode, 0)
        self.assertEqual(self.prepare("--published", "2035-01-02T00:00:00Z").returncode, 2)
        self.assertEqual(output.read_bytes(), original)
        self.write_release(inner_hash="0" * 64)
        self.assertEqual(self.prepare().returncode, 2)
        self.assertEqual(output.read_bytes(), original)
        self.assertEqual((self.out / "latest.json.minisig").read_bytes(), b"existing fixture signature")

    def test_concurrent_preparations_publish_one_complete_file(self):
        urls = [URL + "?mirror=one", URL + "?mirror=two"]
        with ThreadPoolExecutor(max_workers=2) as workers:
            tasks = [workers.submit(self.prepare, "--published", "2035-01-01T00:00:00Z",
                                    "--package-url", url) for url in urls]
            codes = [task.result().returncode for task in tasks]
        self.assertEqual(sorted(codes), [0, 2])
        self.assertEqual(json.loads((self.out / "latest.json").read_bytes())["package"]["url"], urls[codes.index(0)])
        self.assertEqual([p.name for p in self.out.iterdir()], ["latest.json"])

    def test_concurrent_defaults_keep_the_winning_publication_second(self):
        spec = importlib.util.spec_from_file_location("manifest_producer", SCRIPT)
        producer = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(producer)
        candidates = [
            producer.prepare(self.directory, "1.2.3", URL, producer.utc(date), producer.utc("2035-02-01T00:00:00Z"))
            for date in ("2035-01-01T00:00:00Z", "2035-01-01T00:00:01Z")
        ]
        with ThreadPoolExecutor(max_workers=2) as workers:
            tasks = [workers.submit(producer.write_manifest, self.out, value, reuse_publication=True)
                     for value in candidates]
            self.assertEqual([task.result() for task in tasks], [self.out / "latest.json"] * 2)
        self.assertIn(json.loads((self.out / "latest.json").read_bytes()), candidates)

    def test_versions_and_filenames_match_the_update_client(self):
        maximum = "18446744073709551615.0.0+build.1"
        self.write_release(version=maximum, release_version=maximum)
        self.assertEqual(self.prepare("--version", maximum).returncode, 0)
        for index, version in enumerate(("18446744073709551616.0.0", "1.18446744073709551616.0", "1.0.18446744073709551616")):
            self.write_release(version=version, release_version=version)
            stage = self.directory / f"overflow-{index}"
            self.assertEqual(self.prepare("--version", version, "--output-directory", str(stage)).returncode, 2)
            self.assertFalse(stage.exists())
        self.write_release(filename="Navak.Desktop-2.0.0-full.nupkg")
        different = self.directory / "mismatch"
        self.assertEqual(self.prepare("--output-directory", str(different)).returncode, 2)
        self.assertFalse(different.exists())

    def test_https_release_hosts_are_downloadable_urls(self):
        for value in ("https://bad^name.test/file", "https://bad%3cname.test/file",
                      "https://999.1.1.1/file", "https://1.2.3.09/file", "https://９９９。０。０。１/file",
                      "https://xn--.example/file", URL + "#"):
            self.assertEqual(self.prepare("--package-url", value).returncode, 2)
        self.assertFalse(self.out.exists())
        for index, value in enumerate(("https://0x7f.1/file", "https://[::1]/file", "https://t%C3%A9st.example/file")):
            stage = self.directory / f"valid-{index}"
            self.assertEqual(self.prepare("--package-url", value, "--output-directory", str(stage)).returncode, 0)

    def test_a_different_full_package_fails_before_output(self):
        with (self.directory / NAME).open("ab") as stream:
            stream.write(b"x")
        self.assertEqual(self.prepare().returncode, 2)
        self.assertFalse((self.out / "latest.json").exists())

    def test_a_matching_outer_hash_requires_the_same_inner_checksums_and_identity(self):
        self.write_release(inner_hash="0" * 64)
        self.assertEqual(self.prepare().returncode, 2)
        self.write_release(version="2.0.0")
        self.assertEqual(self.prepare().returncode, 2)
        self.assertFalse((self.out / "latest.json").exists())

    def test_invalid_url_and_orphan_signature_leave_the_stage_intact(self):
        self.assertEqual(self.prepare("--package-url", "https://example.test:bad/file").returncode, 2)
        self.out.mkdir()
        signature = self.out / "latest.json.minisig"
        signature.write_bytes(b"prior signature")
        self.assertEqual(self.prepare().returncode, 2)
        self.assertFalse((self.out / "latest.json").exists())
        self.assertEqual(signature.read_bytes(), b"prior signature")


if __name__ == "__main__":
    unittest.main()
