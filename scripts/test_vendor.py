import hashlib
import io
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch
import vendor


class VendorTests(unittest.TestCase):
    def test_bad_download_preserves_existing_asset(self):
        with tempfile.TemporaryDirectory() as d:
            path = Path(d)
            target = path / 'voice.bin'
            target.write_bytes(b'old')
            entry = {'path': 'voice.bin', 'size': 4, 'sha256': hashlib.sha256(b'good').hexdigest()}
            with patch('urllib.request.urlopen', return_value=io.BytesIO(b'evil')):
                with self.assertRaises(ValueError):
                    vendor.fetch(entry, 'https://example.invalid', path)
            self.assertEqual(target.read_bytes(), b'old')
            self.assertEqual(list(path.iterdir()), [target])

    def test_verified_download_is_published(self):
        with tempfile.TemporaryDirectory() as d:
            path = Path(d)
            entry = {'path': 'voice.bin', 'size': 4, 'sha256': hashlib.sha256(b'good').hexdigest()}
            with patch('urllib.request.urlopen', return_value=io.BytesIO(b'good')):
                vendor.fetch(entry, 'https://example.invalid', path)
            self.assertEqual((path / 'voice.bin').read_bytes(), b'good')
            with patch('urllib.request.urlopen', side_effect=AssertionError('must reuse verified asset')):
                vendor.fetch(entry, 'https://example.invalid', path)

    def test_prebuilt_model_uses_local_name_and_preserves_other_models(self):
        with tempfile.TemporaryDirectory() as d:
            path = Path(d)
            entry = {'path': 'onnx/model.onnx', 'filename': 'kokoro_dur.onnx',
                     'size': 4, 'sha256': hashlib.sha256(b'good').hexdigest()}
            with patch('urllib.request.urlopen', return_value=io.BytesIO(b'good')):
                vendor.fetch(entry, 'https://example.invalid', path)
            model = path / entry['filename']
            self.assertEqual(model.read_bytes(), b'good')
            model.write_bytes(b'local')
            with self.assertRaisesRegex(ValueError, 'different model'):
                vendor.fetch(entry, 'https://example.invalid', path)
            self.assertEqual(model.read_bytes(), b'local')
