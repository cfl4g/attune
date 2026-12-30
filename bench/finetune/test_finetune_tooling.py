#!/usr/bin/env python3
"""Offline unit tests for the v3/v3.2 fine-tuning and Colab orchestration tooling.

Runs without a GPU or Colab session: exercises executable runtime paths for
`/v1/systemone` parity checking and acceptance gating, verified-only VM watchdogs,
download-before-check orchestration, post-check failure exit handling, and
generic public-repo hygiene scanning.
"""
from __future__ import annotations

import contextlib
import hashlib
import io
import json
import os
import re
import signal
import stat
import subprocess
import sys
import tarfile
import tempfile
import time
import unittest
from pathlib import Path
from unittest import mock

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import colab_phase_c_archive  # noqa: E402
import colab_stage_b_label  # noqa: E402
import colab_stage_b_train  # noqa: E402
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


def _make_tar_bytes(files: dict[str, bytes]) -> bytes:
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w:gz") as tf:
        for name, data in files.items():
            info = tarfile.TarInfo(name=name)
            info.size = len(data)
            tf.addfile(info, io.BytesIO(data))
    return buf.getvalue()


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

    def test_evaluate_parity_zero_of_ten_and_thresholds(self) -> None:
        zero_agree_rows = [
            {"match": False, "hf_probs": [0.95, 0.05], "gguf_probs": [0.10, 0.90]}
            for _ in range(10)
        ]
        res = vm_parity_check.evaluate_parity(zero_agree_rows)
        self.assertFalse(res["passed"])
        self.assertEqual(res["n"], 10)
        self.assertEqual(res["agree"], 0)
        self.assertEqual(res["agreement"], 0.0)
        self.assertGreater(res["mean_abs_prob_diff"], 0.05)
        self.assertTrue(any("agreement 0/10" in r for r in res["fail_reasons"]))
        self.assertTrue(any("mean_abs_prob_diff" in r for r in res["fail_reasons"]))

        # 10/10 agreement but prob diff exceeds 0.05 must still fail
        drifted_rows = [
            {"match": True, "hf_probs": [0.95, 0.05], "gguf_probs": [0.85, 0.15]}
            for _ in range(10)
        ]
        drifted = vm_parity_check.evaluate_parity(drifted_rows)
        self.assertFalse(drifted["passed"])
        self.assertTrue(any("mean_abs_prob_diff" in r for r in drifted["fail_reasons"]))

        # CLI override relaxes mean prob diff threshold
        relaxed = vm_parity_check.evaluate_parity(drifted_rows, min_agreement=0.90, max_mean_prob_diff=0.15)
        self.assertTrue(relaxed["passed"])

        # 9/10 matching with small diff passes default rule
        good_rows = [
            {"match": i < 9, "hf_probs": [0.95, 0.05], "gguf_probs": [0.94, 0.06]}
            for i in range(10)
        ]
        good = vm_parity_check.evaluate_parity(good_rows)
        self.assertTrue(good["passed"])
        self.assertEqual(good["agree"], 9)

    def test_evaluate_parity_zero_and_missing_comparisons_fail(self) -> None:
        empty = vm_parity_check.evaluate_parity([])
        self.assertFalse(empty["passed"])
        self.assertEqual(empty["n"], 0)
        self.assertTrue(any("zero comparisons" in r for r in empty["fail_reasons"]))

        missing_probs = vm_parity_check.evaluate_parity([{"match": True}])
        self.assertFalse(missing_probs["passed"])
        self.assertTrue(any("missing valid" in r for r in missing_probs["fail_reasons"]))

        missing_match = vm_parity_check.evaluate_parity(
            [{"hf_probs": [0.95, 0.05], "gguf_probs": [0.95, 0.05]}]
            + [{"match": True, "hf_probs": [0.95, 0.05], "gguf_probs": [0.95, 0.05]} for _ in range(9)]
        )
        self.assertFalse(missing_match["passed"])
        self.assertTrue(any("boolean 'match'" in r for r in missing_match["fail_reasons"]))

        nan_probs = vm_parity_check.evaluate_parity(
            [{"match": True, "hf_probs": [float("nan"), 0.05], "gguf_probs": [0.95, 0.05]}]
        )
        self.assertFalse(nan_probs["passed"])
        self.assertTrue(any("non-finite" in r for r in nan_probs["fail_reasons"]))

    def test_main_fails_on_zero_comparisons_empty_val_jsonl(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            td_path = Path(td)
            val_jsonl = td_path / "empty.jsonl"
            val_jsonl.write_text("", encoding="utf-8")
            out_json = td_path / "nested" / "parity.json"
            argv = [
                "vm_parity_check.py",
                "--val-jsonl", str(val_jsonl),
                "--gguf", str(td_path / "model.gguf"),
                "--llama-server", str(td_path / "llama-server"),
                "--out-json", str(out_json),
            ]
            buf = io.StringIO()
            with mock.patch.object(sys, "argv", argv), contextlib.redirect_stdout(buf):
                rc = vm_parity_check.main()

            self.assertEqual(rc, 1)
            self.assertIn("VM_PARITY_FAIL:", buf.getvalue())
            self.assertNotIn("VM_PARITY_OK", buf.getvalue())
            saved = json.loads(out_json.read_text(encoding="utf-8"))
            self.assertFalse(saved["passed"])
            self.assertEqual(saved["n"], 0)

    def test_gguf_only_main_calls_systemone_and_creates_parent_dir(self) -> None:
        rows = _make_parity_rows()
        with tempfile.TemporaryDirectory() as td:
            td_path = Path(td)
            val_jsonl = td_path / "val.jsonl"
            val_jsonl.write_text("\n".join(json.dumps(r) for r in rows) + "\n", encoding="utf-8")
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


class TestVerifiedWatchdog(unittest.TestCase):
    def _make_stub_curl_env(self, td: Path, unassign_marker: Path) -> dict[str, str]:
        bin_dir = td / "bin"
        bin_dir.mkdir()
        curl_stub = bin_dir / "curl"
        curl_stub.write_text(
            f"#!/usr/bin/env bash\necho \"$*\" >> {str(unassign_marker)!r}\n",
            encoding="utf-8",
        )
        curl_stub.chmod(curl_stub.stat().st_mode | stat.S_IXUSR)
        env = os.environ.copy()
        env["PATH"] = f"{bin_dir}:{env.get('PATH', '')}"
        env["TBE_RUNTIME_ADDR"] = "127.0.0.1:9"
        return env

    def _kill_pid_file(self, pid_file: Path) -> None:
        if pid_file.exists():
            txt = pid_file.read_text(encoding="utf-8").strip()
            if txt.isdigit():
                try:
                    os.kill(int(txt), signal.SIGKILL)
                except ProcessLookupError:
                    pass

    def test_watchdog_expiry_unverified_keeps_session_and_warns_repeatedly(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            unassign_marker = root / "unassign.called"
            verified_flag = root / "local_verified.flag"
            pid_file = root / "watchdog.pid"
            run_id_file = root / "watchdog.run_id"
            log_file = root / "watchdog.log"
            mirror_log = root / "live.log"
            env = self._make_stub_curl_env(root, unassign_marker)

            snippet = colab_phase_c_archive.build_verified_watchdog_shell(
                cap_s=0.05,
                log_file=str(log_file),
                label="v3.2 test",
                run_id="v32-test-001",
                session="test-sess-42",
                warn_interval_s=0.08,
                mirror_log=str(mirror_log),
                pid_file=str(pid_file),
                run_id_file=str(run_id_file),
                verified_flag=str(verified_flag),
                legacy_pid_files=(),
                legacy_flags=(),
            )
            try:
                subprocess.run(["bash", "-c", snippet], env=env, check=True)
                warn_deadline = time.time() + 3.0
                warnings: list[str] = []
                log_txt = ""
                while time.time() < warn_deadline:
                    if log_file.exists():
                        log_txt = log_file.read_text(encoding="utf-8")
                        warnings = [ln for ln in log_txt.splitlines() if "[vm-watchdog] WARNING:" in ln]
                        if len(warnings) >= 2:
                            break
                    time.sleep(0.05)

                # Must NOT release while local artifacts are unverified
                self.assertFalse(unassign_marker.exists(), "Watchdog released VM before verification!")
                self.assertGreaterEqual(len(warnings), 2, f"Expected repeated warnings, got: {log_txt!r}")
                for w in warnings:
                    self.assertIn("test-sess-42", w)
                    self.assertIn("s elapsed", w)
                    self.assertIn("colab stop -s test-sess-42", w)
                self.assertIn("[vm-watchdog] WARNING:", mirror_log.read_text(encoding="utf-8"))

                # Once local download + SHA-256 verification finishes and writes run-scoped verified_flag,
                # watchdog releases cleanly without racing the earlier download window.
                verified_flag.write_text("run_id=v32-test-001\n", encoding="utf-8")
                deadline = time.time() + 2.0
                while time.time() < deadline and not unassign_marker.exists():
                    time.sleep(0.05)
                self.assertTrue(unassign_marker.exists(), "Watchdog did not release after verified_flag appeared")
                self.assertIn("/unassign", unassign_marker.read_text(encoding="utf-8"))
            finally:
                self._kill_pid_file(pid_file)

    def test_watchdog_expiry_with_verified_artifacts_releases_session(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            unassign_marker = root / "unassign.called"
            verified_flag = root / "local_verified.flag"
            pid_file = root / "watchdog.pid"
            run_id_file = root / "watchdog.run_id"
            log_file = root / "watchdog.log"
            env = self._make_stub_curl_env(root, unassign_marker)

            snippet = colab_phase_c_archive.build_verified_watchdog_shell(
                cap_s=0.2,
                log_file=str(log_file),
                label="v3.2 test",
                run_id="v32-test-002",
                session="test-sess-99",
                warn_interval_s=0.05,
                pid_file=str(pid_file),
                run_id_file=str(run_id_file),
                verified_flag=str(verified_flag),
                legacy_pid_files=(),
                legacy_flags=(),
            )
            try:
                # Seed a stale flag BEFORE startup so the assertion below proves startup removes it
                verified_flag.write_text("run_id=v32-test-002\n", encoding="utf-8")
                subprocess.run(["bash", "-c", snippet], env=env, check=True)
                self.assertFalse(verified_flag.exists(), "Watchdog startup failed to clear stale verified flag")
                self.assertEqual(run_id_file.read_text(encoding="utf-8").strip(), "v32-test-002")
                verified_flag.write_text("run_id=v32-test-002\n", encoding="utf-8")
                deadline = time.time() + 2.0
                while time.time() < deadline and not unassign_marker.exists():
                    time.sleep(0.05)
                self.assertTrue(unassign_marker.exists(), "Watchdog failed to release verified session at expiry")
                self.assertIn("/unassign", unassign_marker.read_text(encoding="utf-8"))
                log_txt = log_file.read_text(encoding="utf-8")
                self.assertIn("local artifacts are hash-verified", log_txt)
                self.assertNotIn("WARNING:", log_txt)
            finally:
                self._kill_pid_file(pid_file)

    def test_runner_a_verified_watchdog_does_not_release_after_runner_b_starts(self) -> None:
        """Warm-session handoff: Runner A's verified watchdog (and any legacy per-runner watchdog)
        must be stopped and cleared before Runner B starts, so Runner A cannot release the VM
        during Runner B's run."""
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            unassign_marker = root / "unassign.called"
            shared_pid = root / "vm_watchdog.pid"
            shared_run_id = root / "vm_watchdog.run_id"
            shared_flag = root / "vm_local_verified.flag"
            legacy_pid = root / "vm_watchdog_stage_b.pid"
            legacy_flag = root / "stage_b_local_verified.flag"
            log_a = root / "watchdog_a.log"
            log_b = root / "watchdog_b.log"
            log_legacy = root / "watchdog_legacy.log"
            env = self._make_stub_curl_env(root, unassign_marker)

            # Start Runner A (short 0.3s cap) AND a legacy per-runner watchdog (short 0.3s cap)
            snippet_a = colab_phase_c_archive.build_verified_watchdog_shell(
                cap_s=0.3,
                log_file=str(log_a),
                label="Stage B label",
                run_id="stage-b-run-a",
                session="warm-sess-1",
                warn_interval_s=0.05,
                pid_file=str(shared_pid),
                run_id_file=str(shared_run_id),
                verified_flag=str(shared_flag),
                legacy_pid_files=(str(legacy_pid),),
                legacy_flags=(str(legacy_flag),),
            )
            snippet_legacy = colab_phase_c_archive.build_verified_watchdog_shell(
                cap_s=0.3,
                log_file=str(log_legacy),
                label="Legacy runner",
                run_id="legacy-run-0",
                session="warm-sess-1",
                warn_interval_s=0.05,
                pid_file=str(legacy_pid),
                run_id_file=str(root / "legacy.run_id"),
                verified_flag=str(legacy_flag),
                legacy_pid_files=(),
                legacy_flags=(),
            )
            snippet_b = colab_phase_c_archive.build_verified_watchdog_shell(
                cap_s=10.0,
                log_file=str(log_b),
                label="Stage B train",
                run_id="stage-b-train-run-b",
                session="warm-sess-1",
                warn_interval_s=0.1,
                pid_file=str(shared_pid),
                run_id_file=str(shared_run_id),
                verified_flag=str(shared_flag),
                legacy_pid_files=(str(legacy_pid),),
                legacy_flags=(str(legacy_flag),),
            )
            try:
                subprocess.run(["bash", "-c", snippet_a], env=env, check=True)
                subprocess.run(["bash", "-c", snippet_legacy], env=env, check=True)
                # Runner A finishes --dev-only --keep-session and marks its own run verified
                shared_flag.write_text("run_id=stage-b-run-a\n", encoding="utf-8")
                legacy_flag.write_text("run_id=legacy-run-0\n", encoding="utf-8")

                # Runner B starts on the same warm session BEFORE Runner A's cap expires
                subprocess.run(["bash", "-c", snippet_b], env=env, check=True)
                self.assertFalse(shared_flag.exists(), "Runner B did not clear Runner A's verified flag")
                self.assertFalse(legacy_flag.exists(), "Runner B did not clear legacy verified flag")
                self.assertFalse(legacy_pid.exists(), "Runner B did not clear legacy PID file")
                self.assertEqual(shared_run_id.read_text(encoding="utf-8").strip(), "stage-b-train-run-b")

                # Wait well past Runner A's and legacy's 0.3s cap; VM must NOT be released
                time.sleep(0.6)
                self.assertFalse(
                    unassign_marker.exists(),
                    "Runner A or legacy watchdog released the VM after Runner B started!",
                )
            finally:
                self._kill_pid_file(shared_pid)
                self._kill_pid_file(legacy_pid)

    def test_foreign_run_id_flag_does_not_authorize_release(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            unassign_marker = root / "unassign.called"
            shared_pid = root / "vm_watchdog.pid"
            shared_run_id = root / "vm_watchdog.run_id"
            shared_flag = root / "vm_local_verified.flag"
            log_b = root / "watchdog_b.log"
            env = self._make_stub_curl_env(root, unassign_marker)

            snippet_b = colab_phase_c_archive.build_verified_watchdog_shell(
                cap_s=0.05,
                log_file=str(log_b),
                label="Stage B train",
                run_id="run-b-expected",
                session="warm-sess-2",
                warn_interval_s=0.06,
                pid_file=str(shared_pid),
                run_id_file=str(shared_run_id),
                verified_flag=str(shared_flag),
                legacy_pid_files=(),
                legacy_flags=(),
            )
            try:
                subprocess.run(["bash", "-c", snippet_b], env=env, check=True)
                # Write a flag belonging to a DIFFERENT run_id
                shared_flag.write_text("run_id=run-a-foreign\n", encoding="utf-8")

                warn_deadline = time.time() + 3.0
                warnings: list[str] = []
                while time.time() < warn_deadline:
                    if log_b.exists():
                        warnings = [
                            ln for ln in log_b.read_text(encoding="utf-8").splitlines() if "[vm-watchdog] WARNING:" in ln
                        ]
                        if len(warnings) >= 2:
                            break
                    time.sleep(0.05)

                self.assertGreaterEqual(len(warnings), 2)
                self.assertFalse(unassign_marker.exists(), "Watchdog accepted a foreign run_id flag!")

                # Now write the matching run_id -> watchdog must release cleanly
                shared_flag.write_text("run_id=run-b-expected\n", encoding="utf-8")
                deadline = time.time() + 2.0
                while time.time() < deadline and not unassign_marker.exists():
                    time.sleep(0.05)
                self.assertTrue(unassign_marker.exists(), "Watchdog did not release after matching run_id was written")
            finally:
                self._kill_pid_file(shared_pid)


class TestColabV32Durability(unittest.TestCase):
    def _run_v32_main_scenario(
        self,
        *,
        quants: str = "Q5_K_M",
        post_checks_side_effect=None,
        dl_verify_fail: bool = False,
    ) -> tuple[int, str, list[str], dict, Path]:
        td = tempfile.TemporaryDirectory()
        self.addCleanup(td.cleanup)
        root = Path(td.name)
        archive_dir = root / "archive"
        archive_dir.mkdir()
        train_jsonl = root / "train.jsonl"
        val_jsonl = root / "val.jsonl"
        finetune_zip = root / "finetune.zip"
        train_jsonl.write_text('{"a":1}\n', encoding="utf-8")
        val_jsonl.write_text('{"a":2}\n', encoding="utf-8")
        finetune_zip.write_bytes(b"PK\x05\x06" + b"\x00" * 18)

        adapters_tar = _make_tar_bytes(
            {"lightning_v32/best_lora/adapter_model.safetensors": b"adapter-weights"}
        )
        imatrix_tar = _make_tar_bytes({"imatrix.dat": b"imatrix-bytes"})
        gguf_bytes = b"GGUF-v32-test"
        gguf_name = f"attune-lightning-4b-v3.2-{quants.split(',')[0]}.gguf"
        shas_txt = (
            f"{hashlib.sha256(adapters_tar).hexdigest()}  lightning_v32_adapters_logs.tar.gz\n"
            f"{hashlib.sha256(imatrix_tar).hexdigest()}  lightning_v32_imatrix.tar.gz\n"
            f"{hashlib.sha256(gguf_bytes).hexdigest()}  {gguf_name}\n"
        )

        events: list[str] = []
        recorded_meta: dict = {}
        real_run = subprocess.run

        def fake_subproc_run(cmd, **kwargs):
            if cmd[:2] == ["tar", "-xzf"]:
                return real_run(cmd, **kwargs)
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
            if dl_verify_fail:
                return False
            if remote.endswith("lightning_v32_adapters_logs.tar.gz"):
                local.write_bytes(adapters_tar)
            elif remote.endswith("lightning_v32_imatrix.tar.gz"):
                local.write_bytes(imatrix_tar)
            elif remote.endswith(gguf_name):
                local.write_bytes(gguf_bytes)
            else:
                return False
            return colab_v32_train.sha256_file(local) == expected_sha

        def fake_mark_verified(run_id, env):
            events.append(f"mark_verified:{run_id}")
            return True

        def default_post_checks(out_dir, env, gguf_name=gguf_name, **kw):
            events.append(f"post_checks:{gguf_name}")
            return (
                True,
                {
                    "device": "cuda_vm",
                    "endpoint": "/v1/systemone",
                    "n": 10,
                    "agree": 10,
                    "agreement": 1.0,
                    "mean_abs_prob_diff": 0.005,
                    "max_prob_diff": 0.01,
                    "passed": True,
                    "fail_reasons": [],
                },
                [],
            )

        def fake_manifest(adir, meta):
            events.append("manifest")
            recorded_meta.update(meta)

        def fake_stop(reason):
            events.append(f"stop:{reason}")

        argv = [
            "colab_v32_train.py",
            "--repo-root", str(root),
            "--archive-dir", str(archive_dir),
            "--train-jsonl", str(train_jsonl),
            "--val-jsonl", str(val_jsonl),
            "--finetune-zip", str(finetune_zip),
            "--quants", quants,
            "--skip-probe",
            "--skip-upload",
            "--monitor-only",
        ]
        buf = io.StringIO()
        with (
            mock.patch.object(sys, "argv", argv),
            mock.patch.object(colab_v32_train.subprocess, "check_output", return_value="abc123def456\n"),
            mock.patch.object(colab_v32_train, "acquire_a100_80gb", return_value="NVIDIA A100-SXM4-80GB, 81920 MiB"),
            mock.patch.object(colab_v32_train.subprocess, "run", side_effect=fake_subproc_run),
            mock.patch.object(colab_v32_train, "download_and_verify", side_effect=fake_dl_verify),
            mock.patch.object(colab_v32_train, "check_min_free_gib", return_value=None),
            mock.patch.object(colab_v32_train, "read_vm_watchdog_run_id", return_value="v32-mon-run"),
            mock.patch.object(colab_v32_train, "mark_local_artifacts_verified", side_effect=fake_mark_verified),
            mock.patch.object(
                colab_v32_train,
                "run_vm_post_checks_detached",
                side_effect=post_checks_side_effect or default_post_checks,
            ),
            mock.patch.object(colab_v32_train, "build_and_verify_manifest", side_effect=fake_manifest),
            mock.patch.object(colab_v32_train, "stop_session", side_effect=fake_stop),
            mock.patch.object(colab_v32_train.time, "sleep", return_value=None),
            contextlib.redirect_stdout(buf),
        ):
            rc = colab_v32_train.main()
        return rc, buf.getvalue(), events, recorded_meta, archive_dir / "lightning-v3.2"

    def test_main_downloads_and_verifies_before_post_checks_and_release(self) -> None:
        rc, out, events, meta, out_dir = self._run_v32_main_scenario(quants="Q5_K_M")
        self.assertEqual(rc, 0)
        self.assertIn("LIGHTNING_V32_COMPLETE", out)
        self.assertTrue(meta["lightning_v32"]["post_checks_passed"])
        self.assertEqual(meta["lightning_v32"]["post_check_errors"], [])
        self.assertEqual(
            events,
            [
                "download:lightning_v32_adapters_logs.tar.gz",
                "download:lightning_v32_imatrix.tar.gz",
                "download:attune-lightning-4b-v3.2-Q5_K_M.gguf",
                "post_checks:attune-lightning-4b-v3.2-Q5_K_M.gguf",
                "mark_verified:v32-mon-run",
                "manifest",
                "stop:lightning_v32_verified",
            ],
        )
        self.assertTrue((out_dir / "attune-lightning-4b-v3.2-Q5_K_M.gguf").exists())

    def test_download_failure_holds_gpu_without_marking_verified_or_releasing(self) -> None:
        rc, _out, events, _meta, _out_dir = self._run_v32_main_scenario(dl_verify_fail=True)
        self.assertEqual(rc, 5)
        self.assertEqual(events, ["download:lightning_v32_adapters_logs.tar.gz"])

    def test_post_check_failure_keeps_artifacts_releases_gpu_and_exits_nonzero(self) -> None:
        def failing_post(out_dir, env, gguf_name="attune-lightning-4b-v3.2-Q4_K_M.gguf", **kw):
            return (
                True,
                {"n": 10, "agree": 0, "agreement": 0.0, "passed": False, "fail_reasons": ["agreement 0/10 < 0.90"]},
                ["VM parity check failed: agreement 0/10 < 0.90"],
            )

        rc, out, events, meta, out_dir = self._run_v32_main_scenario(
            quants="Q4_K_M", post_checks_side_effect=failing_post
        )
        self.assertEqual(rc, 9)
        self.assertIn("LIGHTNING_V32_POST_CHECKS_FAILED:", out)
        self.assertNotIn("LIGHTNING_V32_COMPLETE", out)
        self.assertTrue((out_dir / "attune-lightning-4b-v3.2-Q4_K_M.gguf").exists())
        self.assertTrue((out_dir / "lightning_v32" / "best_lora" / "adapter_model.safetensors").exists())
        self.assertIn("stop:lightning_v32_artifacts_verified_post_checks_failed", events)
        self.assertFalse(meta["lightning_v32"]["post_checks_passed"])
        self.assertTrue(meta["lightning_v32"]["post_check_errors"])

    def test_post_check_exception_keeps_artifacts_releases_gpu_and_exits_nonzero(self) -> None:
        def crashing_post(out_dir, env, gguf_name="attune-lightning-4b-v3.2-Q4_K_M.gguf", **kw):
            raise RuntimeError("parity runner crashed unexpectedly")

        rc, out, events, meta, out_dir = self._run_v32_main_scenario(
            quants="Q4_K_M", post_checks_side_effect=crashing_post
        )
        self.assertEqual(rc, 9)
        self.assertIn("LIGHTNING_V32_POST_CHECKS_FAILED:", out)
        self.assertNotIn("LIGHTNING_V32_COMPLETE", out)
        self.assertTrue((out_dir / "attune-lightning-4b-v3.2-Q4_K_M.gguf").exists())
        self.assertIn("stop:lightning_v32_artifacts_verified_post_checks_failed", events)
        self.assertFalse(meta["lightning_v32"]["post_checks_passed"])
        self.assertTrue(any("crashed unexpectedly" in e for e in meta["lightning_v32"]["post_check_errors"]))

    def test_detached_parity_polls_http_with_timeout_zero_and_verifies_json(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            out_dir = Path(td)
            report = {
                "device": "cuda_vm",
                "endpoint": "/v1/systemone",
                "n": 10,
                "agree": 10,
                "agreement": 1.0,
                "mean_abs_prob_diff": 0.004,
                "max_prob_diff": 0.0123,
                "passed": True,
                "fail_reasons": [],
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
                adapter_ok, summary, errors = colab_v32_train.run_vm_post_checks_detached(
                    out_dir, {}, poll_interval_s=0.0, max_wait_s=60.0
                )

            self.assertTrue(adapter_ok)
            self.assertTrue(summary["passed"])
            self.assertEqual(summary["endpoint"], "/v1/systemone")
            self.assertEqual(summary["agree"], 10)
            self.assertEqual(errors, [])
            self.assertGreaterEqual(rc_polls["n"], 2)
            exec_calls = [c for c in calls if c[:2] == ["colab", "exec"]]
            self.assertEqual(len(exec_calls), 1)
            self.assertIn("--timeout", exec_calls[0])
            self.assertEqual(exec_calls[0][exec_calls[0].index("--timeout") + 1], "0")

    def test_detached_parity_failure_returns_errors(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            out_dir = Path(td)

            def fake_run(cmd, **kwargs):
                if cmd[:2] == ["colab", "exec"]:
                    return subprocess.CompletedProcess(cmd, 1, stdout="", stderr="transient failure")
                return subprocess.CompletedProcess(cmd, 0, stdout="", stderr="")

            with mock.patch.object(colab_v32_train.subprocess, "run", side_effect=fake_run):
                adapter_ok, summary, errors = colab_v32_train.run_vm_post_checks_detached(
                    out_dir, {}, poll_interval_s=0.0, max_wait_s=10.0
                )

            self.assertFalse(adapter_ok)
            self.assertEqual(summary, {})
            self.assertTrue(errors)

    def test_run_adapter_load_post_check_reports_nonzero_and_exception(self) -> None:
        with mock.patch.object(
            colab_phase_c_archive.subprocess,
            "run",
            return_value=subprocess.CompletedProcess(["colab"], 1, stdout="", stderr="oom"),
        ):
            ok, errs = colab_phase_c_archive.run_adapter_load_post_check(
                "E4B", "google/gemma-4-E4B-it", "/content/work/runs/e4b/best_lora", {}
            )
        self.assertFalse(ok)
        self.assertEqual(errs, ["E4B adapter load check failed (rc=1)"])

        with mock.patch.object(
            colab_phase_c_archive.subprocess,
            "run",
            side_effect=RuntimeError("socket reset"),
        ):
            ok2, errs2 = colab_phase_c_archive.run_adapter_load_post_check(
                "Lightning", "h2oai/h2o-lightning-4b", "/content/work/runs/lgt/best_lora", {}
            )
        self.assertFalse(ok2)
        self.assertEqual(errs2, ["Lightning adapter load check raised: socket reset"])

    def test_sibling_stage_b_train_post_check_failure_releases_gpu_and_exits_nonzero(self) -> None:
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

            bundle_tar = _make_tar_bytes({"lightning_v31b/best_lora/adapter_model.safetensors": b"w"})
            gguf_bytes = b"GGUF-v31b"
            gguf_name = "attune-lightning-4b-v3.1b-Q4_K_M.gguf"
            shas_txt = (
                f"{hashlib.sha256(bundle_tar).hexdigest()}  lightning_v31b_bundle.tar.gz\n"
                f"{hashlib.sha256(gguf_bytes).hexdigest()}  {gguf_name}\n"
            )
            real_run = subprocess.run
            events: list[str] = []

            def fake_run(cmd, **kwargs):
                if cmd[:2] == ["tar", "-xzf"]:
                    return real_run(cmd, **kwargs)
                if cmd[:2] == ["colab", "download"]:
                    Path(cmd[-1]).write_text(shas_txt, encoding="utf-8")
                return subprocess.CompletedProcess(cmd, 0, stdout="", stderr="")

            def fake_dl(remote, local, expected_sha, env):
                local.write_bytes(bundle_tar if remote.endswith(".tar.gz") else gguf_bytes)
                return True

            argv = [
                "colab_stage_b_train.py",
                "--repo-root", str(root),
                "--archive-dir", str(archive_dir),
                "--train-jsonl", str(train_jsonl),
                "--val-jsonl", str(val_jsonl),
                "--finetune-zip", str(finetune_zip),
            ]
            buf = io.StringIO()
            with (
                mock.patch.object(sys, "argv", argv),
                mock.patch.object(colab_stage_b_train.subprocess, "check_output", return_value="deadbeef\n"),
                mock.patch.object(colab_stage_b_train.subprocess, "run", side_effect=fake_run),
                mock.patch.object(colab_stage_b_train, "run_remote_bash", return_value=0),
                mock.patch.object(colab_stage_b_train, "download_and_verify", side_effect=fake_dl),
                mock.patch.object(colab_stage_b_train, "check_min_free_gib", return_value=None),
                mock.patch.object(
                    colab_stage_b_train,
                    "make_watchdog_run_id",
                    return_value="stage-b-train-fixed",
                ),
                mock.patch.object(
                    colab_stage_b_train,
                    "mark_local_artifacts_verified",
                    side_effect=lambda rid, e: events.append(f"mark:{rid}") or True,
                ),
                mock.patch.object(
                    colab_stage_b_train,
                    "run_adapter_load_post_check",
                    return_value=(False, ["VM adapter load check raised: adapter OOM"]),
                ),
                mock.patch.object(
                    colab_stage_b_train,
                    "build_and_verify_manifest",
                    side_effect=lambda a, m: events.append(f"manifest:{m['stage_b_lightning_v31b']['post_checks_passed']}"),
                ),
                mock.patch.object(
                    colab_stage_b_train,
                    "stop_session",
                    side_effect=lambda r: events.append(f"stop:{r}"),
                ),
                contextlib.redirect_stdout(buf),
            ):
                rc = colab_stage_b_train.main()

            self.assertEqual(rc, 9)
            self.assertIn("STAGE_B_LIGHTNING_V31B_POST_CHECKS_FAILED:", buf.getvalue())
            self.assertNotIn("STAGE_B_LIGHTNING_V31B_COMPLETE", buf.getvalue())
            self.assertEqual(
                events,
                [
                    "mark:stage-b-train-fixed",
                    "manifest:False",
                    "stop:stage_b_v31b_artifacts_verified_post_checks_failed",
                ],
            )

    def test_stage_b_dev_only_hash_mismatch_neither_sets_flag_nor_releases(self) -> None:
        good_json = json.dumps({"summary": {"loop": {"acc": 0.95}}}).encode("utf-8")
        corrupt_json = json.dumps({"summary": {"loop": {"acc": 0.12}}}).encode("utf-8")
        good_sha = hashlib.sha256(good_json).hexdigest()

        for keep_session in (True, False):
            with self.subTest(keep_session=keep_session), tempfile.TemporaryDirectory() as td:
                root = Path(td)
                out_dir = root / "out"
                out_dir.mkdir()
                finetune_zip = root / "finetune.zip"
                finetune_zip.write_bytes(b"PK\x05\x06" + b"\x00" * 18)
                export_bin = root / "export-prompts"
                export_bin.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")

                def fake_subproc_run(cmd, **kwargs):
                    if cmd[:2] == ["colab", "download"]:
                        remote, local = cmd[-2], Path(cmd[-1])
                        if remote.endswith("teacher_dev_scores.sha256"):
                            local.write_text(f"{good_sha}  teacher_dev_scores.json\n", encoding="utf-8")
                            return subprocess.CompletedProcess(cmd, 0, stdout="", stderr="")
                    return subprocess.CompletedProcess(cmd, 0, stdout="", stderr="")

                def fake_stream(remote, local, max_attempts=10):
                    local.write_bytes(corrupt_json)
                    return True, 10.0

                argv = [
                    "colab_stage_b_label.py",
                    "--repo-root", str(root),
                    "--out-dir", str(out_dir),
                    "--finetune-zip", str(finetune_zip),
                    "--export-bin", str(export_bin),
                    "--reuse-vm",
                    "--dev-only",
                ]
                if keep_session:
                    argv.append("--keep-session")

                with (
                    mock.patch.object(sys, "argv", argv),
                    mock.patch.object(colab_stage_b_label.subprocess, "run", side_effect=fake_subproc_run),
                    mock.patch.object(colab_stage_b_label, "run_remote_bash", return_value=0),
                    mock.patch.object(colab_phase_c_archive, "stream_download_resumable", side_effect=fake_stream),
                    mock.patch.object(colab_stage_b_label, "mark_local_artifacts_verified") as m_mark,
                    mock.patch.object(colab_stage_b_label, "stop_session") as m_stop,
                ):
                    rc = colab_stage_b_label.main()

                self.assertEqual(rc, 5)
                m_mark.assert_not_called()
                m_stop.assert_not_called()

    def test_stage_b_dev_only_hash_match_sets_flag_and_honors_keep_session(self) -> None:
        good_json = json.dumps({"summary": {"loop": {"acc": 0.95}}}).encode("utf-8")
        good_sha = hashlib.sha256(good_json).hexdigest()

        for keep_session in (True, False):
            with self.subTest(keep_session=keep_session), tempfile.TemporaryDirectory() as td:
                root = Path(td)
                out_dir = root / "out"
                out_dir.mkdir()
                finetune_zip = root / "finetune.zip"
                finetune_zip.write_bytes(b"PK\x05\x06" + b"\x00" * 18)
                export_bin = root / "export-prompts"
                export_bin.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")

                def fake_subproc_run(cmd, **kwargs):
                    if cmd[:2] == ["colab", "download"] and cmd[-2].endswith("teacher_dev_scores.sha256"):
                        Path(cmd[-1]).write_text(f"{good_sha}  teacher_dev_scores.json\n", encoding="utf-8")
                    return subprocess.CompletedProcess(cmd, 0, stdout="", stderr="")

                def fake_stream(remote, local, max_attempts=10):
                    local.write_bytes(good_json)
                    return True, 10.0

                argv = [
                    "colab_stage_b_label.py",
                    "--repo-root", str(root),
                    "--out-dir", str(out_dir),
                    "--finetune-zip", str(finetune_zip),
                    "--export-bin", str(export_bin),
                    "--reuse-vm",
                    "--dev-only",
                ]
                if keep_session:
                    argv.append("--keep-session")

                with (
                    mock.patch.object(sys, "argv", argv),
                    mock.patch.object(colab_stage_b_label.subprocess, "run", side_effect=fake_subproc_run),
                    mock.patch.object(colab_stage_b_label, "run_remote_bash", return_value=0),
                    mock.patch.object(colab_stage_b_label, "make_watchdog_run_id", return_value="stage-b-dev-run"),
                    mock.patch.object(colab_phase_c_archive, "stream_download_resumable", side_effect=fake_stream),
                    mock.patch.object(colab_stage_b_label, "mark_local_artifacts_verified", return_value=True) as m_mark,
                    mock.patch.object(colab_stage_b_label, "stop_session") as m_stop,
                ):
                    rc = colab_stage_b_label.main()

                self.assertEqual(rc, 0)
                m_mark.assert_called_once_with("stage-b-dev-run", mock.ANY)
                if keep_session:
                    m_stop.assert_not_called()
                else:
                    m_stop.assert_called_once_with("stage_b_dev_only_done")

    def test_stage_b_monitor_only_reads_vm_run_id_and_skips_bogus_id_when_missing(self) -> None:
        labels_tar = _make_tar_bytes({"live_map.jsonl": b'{"id":1}\n'})
        labels_sha = hashlib.sha256(labels_tar).hexdigest()
        real_run = subprocess.run

        for vm_run_id in ("stage-b-live-99", None):
            with self.subTest(vm_run_id=vm_run_id), tempfile.TemporaryDirectory() as td:
                root = Path(td)
                out_dir = root / "out"
                out_dir.mkdir()
                finetune_zip = root / "finetune.zip"
                finetune_zip.write_bytes(b"PK\x05\x06" + b"\x00" * 18)
                export_bin = root / "export-prompts"
                export_bin.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")

                def fake_subproc_run(cmd, **kwargs):
                    if cmd[:2] == ["tar", "-xzf"]:
                        return real_run(cmd, **kwargs)
                    if cmd[:2] == ["colab", "download"]:
                        remote, local = cmd[-2], Path(cmd[-1])
                        if remote == "/content/work/stage_b_detached.log":
                            local.write_text("done\n", encoding="utf-8")
                            return subprocess.CompletedProcess(cmd, 0, stdout="", stderr="")
                        if remote == "/content/work/stage_b_detached.rc":
                            local.write_text("0\n", encoding="utf-8")
                            return subprocess.CompletedProcess(cmd, 0, stdout="", stderr="")
                        if remote == "/content/work/stage_b_sha256.txt":
                            local.write_text(f"{labels_sha}  stage_b_labels_final.tar.gz\n", encoding="utf-8")
                            return subprocess.CompletedProcess(cmd, 0, stdout="", stderr="")
                        return subprocess.CompletedProcess(cmd, 1, stdout="", stderr="missing")
                    return subprocess.CompletedProcess(cmd, 0, stdout="", stderr="")

                def fake_dl_verify(remote, local, expected_sha, env):
                    local.write_bytes(labels_tar)
                    return True

                argv = [
                    "colab_stage_b_label.py",
                    "--repo-root", str(root),
                    "--out-dir", str(out_dir),
                    "--finetune-zip", str(finetune_zip),
                    "--export-bin", str(export_bin),
                    "--monitor-only",
                ]
                with (
                    mock.patch.object(sys, "argv", argv),
                    mock.patch.object(colab_stage_b_label.subprocess, "run", side_effect=fake_subproc_run),
                    mock.patch.object(colab_stage_b_label, "download_and_verify", side_effect=fake_dl_verify),
                    mock.patch.object(colab_stage_b_label, "read_vm_watchdog_run_id", return_value=vm_run_id),
                    mock.patch.object(colab_stage_b_label, "mark_local_artifacts_verified", return_value=True) as m_mark,
                    mock.patch.object(colab_stage_b_label, "stop_session") as m_stop,
                    mock.patch.object(colab_stage_b_label.time, "sleep", return_value=None),
                ):
                    rc = colab_stage_b_label.main()

                self.assertEqual(rc, 0)
                m_stop.assert_called_once_with("stage_b_labels_ready_for_review")
                if vm_run_id is not None:
                    m_mark.assert_called_once_with(vm_run_id, mock.ANY)
                else:
                    m_mark.assert_not_called()

    def test_mark_and_read_watchdog_run_id_roundtrip_with_fallback(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            flag_dest = root / "vm_local_verified.flag"
            run_id_src = root / "vm_watchdog.run_id"
            run_id_src.write_text("v32-real-roundtrip\n", encoding="utf-8")

            # 1. read_vm_watchdog_run_id reads valid single-line run_id and rejects multiline
            def fake_dl_run_id(cmd, **kwargs):
                Path(cmd[-1]).write_text(run_id_src.read_text(encoding="utf-8"), encoding="utf-8")
                return subprocess.CompletedProcess(cmd, 0, stdout="", stderr="")

            with mock.patch.object(colab_phase_c_archive.subprocess, "run", side_effect=fake_dl_run_id):
                self.assertEqual(
                    colab_phase_c_archive.read_vm_watchdog_run_id({}, run_id_file=str(run_id_src)),
                    "v32-real-roundtrip",
                )
            run_id_src.write_text("bad\nmultiline\n", encoding="utf-8")
            with mock.patch.object(colab_phase_c_archive.subprocess, "run", side_effect=fake_dl_run_id):
                self.assertIsNone(colab_phase_c_archive.read_vm_watchdog_run_id({}, run_id_file=str(run_id_src)))

            # 2. mark_local_artifacts_verified upload path writes exact `run_id=...` line
            def fake_upload_ok(cmd, **kwargs):
                if cmd[:2] == ["colab", "upload"]:
                    flag_dest.write_text(Path(cmd[-2]).read_text(encoding="utf-8"), encoding="utf-8")
                    return subprocess.CompletedProcess(cmd, 0, stdout="", stderr="")
                raise AssertionError(f"Unexpected fallback call: {cmd}")

            with mock.patch.object(colab_phase_c_archive.subprocess, "run", side_effect=fake_upload_ok):
                self.assertTrue(
                    colab_phase_c_archive.mark_local_artifacts_verified(
                        "v32-real-roundtrip", {}, verified_flag=str(flag_dest)
                    )
                )
            self.assertIn("run_id=v32-real-roundtrip\n", flag_dest.read_text(encoding="utf-8"))

            # 3. Timeout on upload falls back cleanly to colab exec
            exec_inputs: list[str] = []

            def fake_upload_timeout(cmd, **kwargs):
                if cmd[:2] == ["colab", "upload"]:
                    raise subprocess.TimeoutExpired(cmd, 60)
                if cmd[:2] == ["colab", "exec"]:
                    exec_inputs.append(kwargs["input"])
                    return subprocess.CompletedProcess(cmd, 0, stdout="", stderr="")
                return subprocess.CompletedProcess(cmd, 1, stdout="", stderr="")

            with mock.patch.object(colab_phase_c_archive.subprocess, "run", side_effect=fake_upload_timeout):
                self.assertTrue(
                    colab_phase_c_archive.mark_local_artifacts_verified(
                        "v32-real-roundtrip", {}, verified_flag=str(flag_dest)
                    )
                )
            self.assertEqual(len(exec_inputs), 1)
            self.assertIn("run_id=v32-real-roundtrip", exec_inputs[0])

            # 4. Invalid run_id (empty or multiline) is rejected
            with self.assertRaises(ValueError):
                colab_phase_c_archive.mark_local_artifacts_verified("bad\nid", {})
            with self.assertRaises(ValueError):
                colab_phase_c_archive.build_verified_watchdog_shell(1, "/tmp/l", "x", run_id="  \n ")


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
