#!/usr/bin/env python3
"""Offline unit tests for the v3/v3.2 fine-tuning and Colab orchestration tooling.

Runs without a GPU or Colab session: exercises executable runtime paths for
`/v1/systemone` parity checking, download-before-check orchestration, detached
HTTP-polled VM post-checks, and generic public-repo hygiene scanning.
"""
from __future__ import annotations

import hashlib
import io
import json
import re
import subprocess
import sys
import tarfile
import tempfile
import unittest
from pathlib import Path
from unittest import mock

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import colab_v32_train  # noqa: E402
import vm_parity_check  # noqa: E402


def _make_parity_rows() -> list[dict]:
    kinds = [
        ("asked_you", "noul", ["true", "false"], "true"),
        ("asked_you", "noul", ["true", "false"], "false"),
        ("dateless_commitment", "noul", ["true", "false"], "true"),
        ("closes", "choice", ["l0", "none"], "l0"),
        ("decision", "noul", ["true", "false"], "true"),
        ("action", "noul", ["true", "false"], "true"),
        ("loop", "noul", ["true", "false"], "true"),
        ("alert_window", "noul", ["true", "false"], "true"),
        ("agenda_done", "noul", ["true", "false"], "true"),
        ("live_speaker_names", "choice", ["s0", "none"], "s0"),
    ]
    rows = []
    for i, (kind, qtype, keys, target) in enumerate(kinds):
        opts = "\n".join(f"{chr(65 + j)}) {k}: Option {k}" for j, k in enumerate(keys))
        rows.append(
            {
                "question_kind": kind,
                "language": "en",
                "meeting_id": f"m-{i}",
                "state": f"state-{i}",
                "qtype": qtype,
                "option_keys": keys,
                "target_key": target,
                "prompt": (
                    f"<|im_start|>user\nstate:\nstate-{i}\n"
                    f"question: Question for {kind}?\n"
                    f"options:\n{opts}<|im_end|>\n"
                ),
            }
        )
    return rows


class TestVmParityCheck(unittest.TestCase):
    def test_reconstruct_question_noul_and_choice(self) -> None:
        rows = _make_parity_rows()
        q_noul = vm_parity_check.reconstruct_question(rows[0])
        self.assertEqual(q_noul, {"type": "noul", "instructions": "Question for asked_you?"})

        q_choice = vm_parity_check.reconstruct_question(rows[9])
        self.assertEqual(q_choice["type"], "choice")
        self.assertEqual(q_choice["instructions"], "Question for live_speaker_names?")
        self.assertEqual(q_choice["criteria"], {"s0": "Option s0", "none": "Option none"})

    def test_reconstruct_question_rejects_malformed_prompt(self) -> None:
        with self.assertRaises(ValueError):
            vm_parity_check.reconstruct_question(
                {"question_kind": "asked_you", "qtype": "noul", "prompt": "no delimiter here"}
            )
        with self.assertRaises(ValueError):
            vm_parity_check.reconstruct_question(
                {
                    "question_kind": "live_speaker_names",
                    "qtype": "choice",
                    "option_keys": ["s0", "s1", "none"],
                    "prompt": "<|im_start|>user\nquestion: Who?\noptions:\nA) s0: Speaker 1<|im_end|>\n",
                }
            )

    def test_parse_systemone_answer_noul_and_choice(self) -> None:
        idx, key, probs = vm_parity_check.parse_systemone_answer(
            {"noul": 0.88}, ["true", "false"], "noul"
        )
        self.assertEqual((idx, key), (0, "true"))
        self.assertAlmostEqual(probs[0], 0.88, places=6)
        self.assertAlmostEqual(probs[1], 0.12, places=6)

        idx2, key2, probs2 = vm_parity_check.parse_systemone_answer(
            {"choice": "s1", "probabilities": {"s0": 0.1, "s1": 0.85, "none": 0.05}},
            ["s0", "s1", "none"],
            "choice",
        )
        self.assertEqual((idx2, key2), (1, "s1"))
        self.assertEqual(probs2, [0.1, 0.85, 0.05])

        with self.assertRaises(ValueError):
            vm_parity_check.parse_systemone_answer({}, ["true", "false"], "noul")
        with self.assertRaises(ValueError):
            vm_parity_check.parse_systemone_answer({"probabilities": {"s0": 0.5}}, ["s0", "none"], "choice")

    def test_pick_indices_selects_ten_including_pos_and_neg_asked_you(self) -> None:
        rows = _make_parity_rows()
        picked = vm_parity_check.pick_indices(rows)
        self.assertEqual(len(picked), 10)
        self.assertEqual(len(set(picked)), 10)
        self.assertEqual(rows[picked[0]]["target_key"], "true")
        self.assertEqual(rows[picked[1]]["target_key"], "false")

    def test_gguf_only_main_calls_systemone_and_creates_parent_dir(self) -> None:
        rows = _make_parity_rows()
        with tempfile.TemporaryDirectory() as td:
            td_path = Path(td)
            val_jsonl = td_path / "val.jsonl"
            val_jsonl.write_text("\n".join(json.dumps(r) for r in rows) + "\n", encoding="utf-8")
            # Intentionally nested non-existent parent directory to exercise mkdir before opening srv_log
            out_json = td_path / "nested" / "sub" / "parity.json"

            seen_urls: list[str] = []

            class _FakeResp:
                def __init__(self, status: int, body: bytes = b"") -> None:
                    self.status = status
                    self._body = body

                def read(self) -> bytes:
                    return self._body

                def __enter__(self) -> _FakeResp:
                    return self

                def __exit__(self, *exc: object) -> None:
                    return None

            def fake_urlopen(req_or_url, timeout=None):
                if isinstance(req_or_url, str):
                    seen_urls.append(req_or_url)
                    return _FakeResp(200)
                url = req_or_url.full_url
                seen_urls.append(url)
                payload = json.loads(req_or_url.data.decode("utf-8"))
                q = payload["questions"]["q0"]
                if q["type"] == "noul":
                    body = json.dumps({"answers": {"q0": {"noul": 0.91}}}).encode("utf-8")
                else:
                    first_key = next(iter(q["criteria"].keys()))
                    body = json.dumps(
                        {
                            "answers": {
                                "q0": {
                                    "choice": first_key,
                                    "probabilities": {k: (0.9 if k == first_key else 0.1) for k in q["criteria"]},
                                }
                            }
                        }
                    ).encode("utf-8")
                return _FakeResp(200, body)

            fake_proc = mock.MagicMock()
            fake_proc.wait.return_value = 0

            argv = [
                "vm_parity_check.py",
                "--val-jsonl", str(val_jsonl),
                "--gguf", str(td_path / "model.gguf"),
                "--llama-server", str(td_path / "llama-server"),
                "--out-json", str(out_json),
                "--port", "18999",
                "--gguf-only",
            ]
            with (
                mock.patch.object(sys, "argv", argv),
                mock.patch.object(vm_parity_check.subprocess, "Popen", return_value=fake_proc),
                mock.patch.object(vm_parity_check.urllib.request, "urlopen", side_effect=fake_urlopen),
            ):
                rc = vm_parity_check.main()

            self.assertEqual(rc, 0)
            self.assertTrue(out_json.with_suffix(".llama_server.log").exists())
            post_urls = [u for u in seen_urls if not u.endswith("/health")]
            self.assertEqual(len(post_urls), 10)
            for u in post_urls:
                self.assertTrue(u.endswith("/v1/systemone"), f"Unexpected endpoint URL: {u}")
                self.assertNotIn("/completion", u)
            fake_proc.terminate.assert_called_once()


class TestColabV32Durability(unittest.TestCase):
    def _make_tar_bytes(self, files: dict[str, bytes]) -> bytes:
        buf = io.BytesIO()
        with tarfile.open(fileobj=buf, mode="w:gz") as tf:
            for name, data in files.items():
                info = tarfile.TarInfo(name=name)
                info.size = len(data)
                tf.addfile(info, io.BytesIO(data))
        return buf.getvalue()

    def test_main_downloads_and_verifies_before_post_checks_and_release(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            archive_dir = root / "archive"
            archive_dir.mkdir()
            train_jsonl = root / "train.jsonl"
            val_jsonl = root / "val.jsonl"
            finetune_zip = root / "finetune.zip"
            train_jsonl.write_text('{"a":1}\n', encoding="utf-8")
            val_jsonl.write_text('{"a":2}\n', encoding="utf-8")
            finetune_zip.write_bytes(b"PK\x05\x06" + b"\x00" * 18)

            adapters_tar = self._make_tar_bytes(
                {"lightning_v32/best_lora/adapter_model.safetensors": b"adapter-weights"}
            )
            imatrix_tar = self._make_tar_bytes({"imatrix.dat": b"imatrix-bytes"})
            gguf_bytes = b"GGUF-v32-q5km"
            gguf_name = "attune-lightning-4b-v3.2-Q5_K_M.gguf"
            shas_txt = (
                f"{hashlib.sha256(adapters_tar).hexdigest()}  lightning_v32_adapters_logs.tar.gz\n"
                f"{hashlib.sha256(imatrix_tar).hexdigest()}  lightning_v32_imatrix.tar.gz\n"
                f"{hashlib.sha256(gguf_bytes).hexdigest()}  {gguf_name}\n"
            )

            events: list[str] = []

            def fake_subproc_run(cmd, **kwargs):
                if cmd[:2] == ["colab", "download"]:
                    remote, local = cmd[-2], Path(cmd[-1])
                    if remote == "/content/v32_vm.log":
                        local.write_text(
                            "[DecisionDataset] train truncated=0 skipped=0\n"
                            "[DecisionDataset] val truncated=0 skipped=0\n",
                            encoding="utf-8",
                        )
                        return subprocess.CompletedProcess(cmd, 0, stdout="", stderr="")
                    if remote == "/content/v32_vm.rc":
                        local.write_text("0\n", encoding="utf-8")
                        return subprocess.CompletedProcess(cmd, 0, stdout="", stderr="")
                    if remote == "/content/work/lightning_v32_sha256.txt":
                        local.write_text(shas_txt, encoding="utf-8")
                        return subprocess.CompletedProcess(cmd, 0, stdout="", stderr="")
                if cmd[:2] == ["colab", "exec"]:
                    return subprocess.CompletedProcess(cmd, 0, stdout="HB_OK\n", stderr="")
                return subprocess.CompletedProcess(cmd, 0, stdout="", stderr="")

            def fake_dl_verify(remote, local, expected_sha, env):
                events.append(f"download:{Path(remote).name}")
                if remote.endswith("lightning_v32_adapters_logs.tar.gz"):
                    local.write_bytes(adapters_tar)
                elif remote.endswith("lightning_v32_imatrix.tar.gz"):
                    local.write_bytes(imatrix_tar)
                elif remote.endswith(gguf_name):
                    local.write_bytes(gguf_bytes)
                else:
                    return False
                return colab_v32_train.sha256_file(local) == expected_sha

            def fake_post_checks(out_dir, env, gguf_name="attune-lightning-4b-v3.2-Q4_K_M.gguf", **kw):
                events.append(f"post_checks:{gguf_name}")
                return True, {"endpoint": "/v1/systemone", "n": 10, "agree": 10, "max_prob_diff": 0.01}

            def fake_manifest(adir, meta):
                events.append("manifest")

            def fake_stop(reason):
                events.append(f"stop:{reason}")

            argv = [
                "colab_v32_train.py",
                "--repo-root", str(root),
                "--archive-dir", str(archive_dir),
                "--train-jsonl", str(train_jsonl),
                "--val-jsonl", str(val_jsonl),
                "--finetune-zip", str(finetune_zip),
                "--quants", "Q5_K_M",
                "--skip-probe",
                "--skip-upload",
                "--monitor-only",
            ]
            real_run = subprocess.run

            def dispatch_run(cmd, **kwargs):
                if cmd[:2] == ["tar", "-xzf"]:
                    return real_run(cmd, **kwargs)
                return fake_subproc_run(cmd, **kwargs)

            with (
                mock.patch.object(sys, "argv", argv),
                mock.patch.object(colab_v32_train.subprocess, "check_output", return_value="abc123def456\n"),
                mock.patch.object(colab_v32_train, "acquire_a100_80gb", return_value="NVIDIA A100-SXM4-80GB, 81920 MiB"),
                mock.patch.object(colab_v32_train.subprocess, "run", side_effect=dispatch_run),
                mock.patch.object(colab_v32_train, "download_and_verify", side_effect=fake_dl_verify),
                mock.patch.object(colab_v32_train, "check_min_free_gib", return_value=None),
                mock.patch.object(colab_v32_train, "run_vm_post_checks_detached", side_effect=fake_post_checks),
                mock.patch.object(colab_v32_train, "build_and_verify_manifest", side_effect=fake_manifest),
                mock.patch.object(colab_v32_train, "stop_session", side_effect=fake_stop),
                mock.patch.object(colab_v32_train.time, "sleep", return_value=None),
            ):
                rc = colab_v32_train.main()

            self.assertEqual(rc, 0)
            self.assertEqual(
                events,
                [
                    "download:lightning_v32_adapters_logs.tar.gz",
                    "download:lightning_v32_imatrix.tar.gz",
                    f"download:{gguf_name}",
                    f"post_checks:{gguf_name}",
                    "manifest",
                    "stop:lightning_v32_verified",
                ],
            )

    def test_download_failure_holds_gpu_without_post_checks_or_release(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            archive_dir = root / "archive"
            archive_dir.mkdir()
            train_jsonl = root / "train.jsonl"
            val_jsonl = root / "val.jsonl"
            finetune_zip = root / "finetune.zip"
            train_jsonl.write_text('{"a":1}\n', encoding="utf-8")
            val_jsonl.write_text('{"a":2}\n', encoding="utf-8")
            finetune_zip.write_bytes(b"PK\x05\x06" + b"\x00" * 18)

            shas_txt = (
                f"{'a' * 64}  lightning_v32_adapters_logs.tar.gz\n"
                f"{'b' * 64}  lightning_v32_imatrix.tar.gz\n"
                f"{'c' * 64}  attune-lightning-4b-v3.2-Q4_K_M.gguf\n"
            )

            def fake_subproc_run(cmd, **kwargs):
                if cmd[:2] == ["colab", "download"]:
                    remote, local = cmd[-2], Path(cmd[-1])
                    if remote == "/content/v32_vm.log":
                        local.write_text(
                            "[DecisionDataset] train truncated=0 skipped=0\n"
                            "[DecisionDataset] val truncated=0 skipped=0\n",
                            encoding="utf-8",
                        )
                    elif remote == "/content/v32_vm.rc":
                        local.write_text("0\n", encoding="utf-8")
                    elif remote == "/content/work/lightning_v32_sha256.txt":
                        local.write_text(shas_txt, encoding="utf-8")
                return subprocess.CompletedProcess(cmd, 0, stdout="HB_OK\n", stderr="")

            argv = [
                "colab_v32_train.py",
                "--repo-root", str(root),
                "--archive-dir", str(archive_dir),
                "--train-jsonl", str(train_jsonl),
                "--val-jsonl", str(val_jsonl),
                "--finetune-zip", str(finetune_zip),
                "--skip-probe",
                "--skip-upload",
                "--monitor-only",
            ]
            with (
                mock.patch.object(sys, "argv", argv),
                mock.patch.object(colab_v32_train.subprocess, "check_output", return_value="abc123def456\n"),
                mock.patch.object(colab_v32_train, "acquire_a100_80gb", return_value="NVIDIA A100-SXM4-80GB, 81920 MiB"),
                mock.patch.object(colab_v32_train.subprocess, "run", side_effect=fake_subproc_run),
                mock.patch.object(colab_v32_train, "download_and_verify", return_value=False),
                mock.patch.object(colab_v32_train, "run_vm_post_checks_detached") as m_post,
                mock.patch.object(colab_v32_train, "stop_session") as m_stop,
                mock.patch.object(colab_v32_train.time, "sleep", return_value=None),
            ):
                rc = colab_v32_train.main()

            self.assertEqual(rc, 5)
            m_post.assert_not_called()
            m_stop.assert_not_called()

    def test_detached_parity_polls_http_with_timeout_zero_and_verifies_json(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            out_dir = Path(td)
            report = {
                "device": "cuda_vm",
                "endpoint": "/v1/systemone",
                "n": 10,
                "agree": 10,
                "max_prob_diff": 0.0123,
            }
            report_bytes = json.dumps(report).encode("utf-8")
            report_sha = hashlib.sha256(report_bytes).hexdigest()

            calls: list[list[str]] = []
            rc_polls = {"n": 0}

            def fake_run(cmd, **kwargs):
                calls.append(cmd)
                if cmd[:2] == ["colab", "upload"]:
                    return subprocess.CompletedProcess(cmd, 0, stdout="", stderr="")
                if cmd[:2] == ["colab", "exec"]:
                    return subprocess.CompletedProcess(cmd, 0, stdout="PARITY_DETACHED_LAUNCH_OK\n", stderr="")
                if cmd[:2] == ["colab", "download"]:
                    remote, local = cmd[-2], Path(cmd[-1])
                    if remote == "/content/v32_parity.rc":
                        rc_polls["n"] += 1
                        if rc_polls["n"] == 1:
                            return subprocess.CompletedProcess(cmd, 1, stdout="", stderr="not ready")
                        local.write_text("0,0,0\n", encoding="utf-8")
                        return subprocess.CompletedProcess(cmd, 0, stdout="", stderr="")
                    if remote == "/content/v32_parity.log":
                        local.write_text("ADAPTER_LOAD_OK: ok\nVM_PARITY_OK: 10/10\n", encoding="utf-8")
                        return subprocess.CompletedProcess(cmd, 0, stdout="", stderr="")
                    if remote == "/content/v32_parity.sha256":
                        local.write_text(report_sha + "\n", encoding="utf-8")
                        return subprocess.CompletedProcess(cmd, 0, stdout="", stderr="")
                return subprocess.CompletedProcess(cmd, 0, stdout="", stderr="")

            def fake_dl_verify(remote, local, expected_sha, env):
                self.assertEqual(remote, "/content/work/runs/v32_hf_vs_gguf_10.json")
                self.assertEqual(expected_sha, report_sha)
                local.write_bytes(report_bytes)
                return True

            with (
                mock.patch.object(colab_v32_train.subprocess, "run", side_effect=fake_run),
                mock.patch.object(colab_v32_train, "download_and_verify", side_effect=fake_dl_verify),
                mock.patch.object(colab_v32_train.time, "sleep", return_value=None),
            ):
                adapter_ok, summary = colab_v32_train.run_vm_post_checks_detached(
                    out_dir, {}, poll_interval_s=0.0, max_wait_s=60.0
                )

            self.assertTrue(adapter_ok)
            self.assertEqual(summary["endpoint"], "/v1/systemone")
            self.assertEqual(summary["agree"], 10)
            self.assertGreaterEqual(rc_polls["n"], 2)
            exec_calls = [c for c in calls if c[:2] == ["colab", "exec"]]
            self.assertEqual(len(exec_calls), 1)
            self.assertIn("--timeout", exec_calls[0])
            self.assertEqual(exec_calls[0][exec_calls[0].index("--timeout") + 1], "0")

    def test_detached_parity_failure_is_non_fatal(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            out_dir = Path(td)

            def fake_run(cmd, **kwargs):
                if cmd[:2] == ["colab", "exec"]:
                    return subprocess.CompletedProcess(cmd, 1, stdout="", stderr="transient failure")
                return subprocess.CompletedProcess(cmd, 0, stdout="", stderr="")

            with mock.patch.object(colab_v32_train.subprocess, "run", side_effect=fake_run):
                adapter_ok, summary = colab_v32_train.run_vm_post_checks_detached(
                    out_dir, {}, poll_interval_s=0.0, max_wait_s=10.0
                )

            self.assertFalse(adapter_ok)
            self.assertEqual(summary, {})


class TestPublicRepoHygiene(unittest.TestCase):
    def test_no_local_home_paths_or_tokens_in_bench_finetune(self) -> None:
        forbidden = [
            re.compile(r"(?:/Users/[A-Za-z0-9._-]+/|/home/[A-Za-z0-9._-]+/|C:\\{1,2}Users\\{1,2}[A-Za-z0-9._-]+)"),
            re.compile(r"ya29\.[A-Za-z0-9._-]{15,}"),
            re.compile(r"hf_[A-Za-z0-9]{15,}"),
            re.compile(r"ghp_[A-Za-z0-9]{15,}"),
        ]
        for path in sorted(HERE.rglob("*")):
            if not path.is_file() or "__pycache__" in path.parts or path.name == Path(__file__).name:
                continue
            if path.suffix not in (".py", ".sh", ".json", ".md"):
                continue
            txt = path.read_text(encoding="utf-8", errors="replace")
            for pat in forbidden:
                self.assertIsNone(
                    pat.search(txt),
                    f"Forbidden pattern {pat.pattern!r} found in {path.relative_to(HERE)}",
                )


if __name__ == "__main__":
    unittest.main()
