#!/usr/bin/env python3
"""Offline unit tests for the v3/v3.2 fine-tuning and Colab orchestration tooling.

Runs without a GPU or Colab session: exercises `/v1/systemone` parity gating,
warn-only overtime watchdogs, monitor-only run-ID release guards, dev-only
SHA-256 verification, post-check failure exit codes, and public-repo hygiene.
"""
from __future__ import annotations

import contextlib
import hashlib
import io
import json
import os
import re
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
        self.assertEqual(
            vm_parity_check.reconstruct_question(rows[0]),
            {"type": "noul", "instructions": "Question for asked_you?"},
        )
        q_choice = vm_parity_check.reconstruct_question(rows[9])
        self.assertEqual(q_choice["type"], "choice")
        self.assertEqual(q_choice["criteria"], {"s0": "Option s0", "none": "Option none"})

    def test_reconstruct_question_rejects_malformed_prompt(self) -> None:
        with self.assertRaises(ValueError):
            vm_parity_check.reconstruct_question(
                {"question_kind": "asked_you", "qtype": "noul", "prompt": "no delimiter"}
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
        idx, key, probs = vm_parity_check.parse_systemone_answer({"noul": 0.88}, ["true", "false"], "noul")
        self.assertEqual((idx, key), (0, "true"))
        self.assertAlmostEqual(probs[0], 0.88, places=6)
        self.assertAlmostEqual(probs[1], 0.12, places=6)

        idx2, key2, probs2 = vm_parity_check.parse_systemone_answer(
            {"choice": "s1", "probabilities": {"s0": 0.1, "s1": 0.85, "none": 0.05}},
            ["s0", "s1", "none"],
            "choice",
        )
        self.assertEqual((idx2, key2, probs2), (1, "s1", [0.1, 0.85, 0.05]))

        with self.assertRaises(ValueError):
            vm_parity_check.parse_systemone_answer({}, ["true", "false"], "noul")
        with self.assertRaises(ValueError):
            vm_parity_check.parse_systemone_answer({"probabilities": {"s0": 0.5}}, ["s0", "none"], "choice")

    def test_pick_indices_selects_ten_including_pos_and_neg_asked_you(self) -> None:
        rows = _make_parity_rows()
        picked = vm_parity_check.pick_indices(rows)
        self.assertEqual(len(picked), 10)
        self.assertEqual(len(set(picked)), 10)
        self.assertEqual((rows[picked[0]]["target_key"], rows[picked[1]]["target_key"]), ("true", "false"))

    def test_evaluate_parity_zero_of_ten_and_thresholds(self) -> None:
        zero_agree = [{"match": False, "hf_probs": [0.95, 0.05], "gguf_probs": [0.10, 0.90]} for _ in range(10)]
        res = vm_parity_check.evaluate_parity(zero_agree)
        self.assertFalse(res["passed"])
        self.assertEqual((res["n"], res["agree"], res["agreement"]), (10, 0, 0.0))
        self.assertTrue(any("agreement 0/10" in r for r in res["fail_reasons"]))

        drifted = [{"match": True, "hf_probs": [0.95, 0.05], "gguf_probs": [0.85, 0.15]} for _ in range(10)]
        self.assertFalse(vm_parity_check.evaluate_parity(drifted)["passed"])
        self.assertTrue(vm_parity_check.evaluate_parity(drifted, min_agreement=0.90, max_mean_prob_diff=0.15)["passed"])

        good = [{"match": i < 9, "hf_probs": [0.95, 0.05], "gguf_probs": [0.94, 0.06]} for i in range(10)]
        self.assertTrue(vm_parity_check.evaluate_parity(good)["passed"])

    def test_evaluate_parity_zero_and_missing_comparisons_fail(self) -> None:
        empty = vm_parity_check.evaluate_parity([])
        self.assertFalse(empty["passed"])
        self.assertEqual(empty["n"], 0)

        self.assertFalse(vm_parity_check.evaluate_parity([{"match": True}])["passed"])
        missing_match = vm_parity_check.evaluate_parity(
            [{"hf_probs": [0.95, 0.05], "gguf_probs": [0.95, 0.05]}]
            + [{"match": True, "hf_probs": [0.95, 0.05], "gguf_probs": [0.95, 0.05]} for _ in range(9)]
        )
        self.assertFalse(missing_match["passed"])
        nan_probs = vm_parity_check.evaluate_parity(
            [{"match": True, "hf_probs": [float("nan"), 0.05], "gguf_probs": [0.95, 0.05]}]
        )
        self.assertFalse(nan_probs["passed"])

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
            self.assertEqual((saved["passed"], saved["n"]), (False, 0))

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
                    self.status, self._body = status, body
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
                seen_urls.append(req_or_url.full_url)
                q = json.loads(req_or_url.data.decode("utf-8"))["questions"]["q0"]
                if q["type"] == "noul":
                    body = json.dumps({"answers": {"q0": {"noul": 0.91}}}).encode("utf-8")
                else:
                    k0 = next(iter(q["criteria"]))
                    body = json.dumps({"answers": {"q0": {"choice": k0, "probabilities": {k: (0.9 if k == k0 else 0.1) for k in q["criteria"]}}}}).encode("utf-8")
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
                self.assertTrue(u.endswith("/v1/systemone"))
                self.assertNotIn("/completion", u)
            fake_proc.terminate.assert_called_once()


class TestOvertimeWatchdog(unittest.TestCase):
    def _make_stub_env(self, td: Path, unassign_marker: Path, kill_marker: Path) -> dict[str, str]:
        bin_dir = td / "bin"
        bin_dir.mkdir()
        for name, marker in (("curl", unassign_marker), ("kill", kill_marker)):
            stub = bin_dir / name
            stub.write_text(f"#!/usr/bin/env bash\necho \"$*\" >> {str(marker)!r}\n", encoding="utf-8")
            stub.chmod(stub.stat().st_mode | stat.S_IXUSR)
        env = os.environ.copy()
        env["PATH"] = f"{bin_dir}:{env.get('PATH', '')}"
        env["TBE_RUNTIME_ADDR"] = "127.0.0.1:9"
        return env

    def test_watchdog_never_calls_unassign_in_any_state(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            unassign_marker = root / "unassign.called"
            kill_marker = root / "kill.called"
            run_id_file = root / "vm_watchdog.run_id"
            log_file = root / "watchdog.log"
            mirror_log = root / "live.log"
            env = self._make_stub_env(root, unassign_marker, kill_marker)

            # Even if a stale verified-flag file happens to exist, watchdog must never unassign
            (root / "vm_local_verified.flag").write_text("run_id=v32-test-001\n", encoding="utf-8")
            snippet = colab_phase_c_archive.build_overtime_watchdog_shell(
                cap_s=0.05,
                log_file=str(log_file),
                label="v3.2 test",
                run_id="v32-test-001",
                session="test-sess-42",
                warn_interval_s=0.06,
                mirror_log=str(mirror_log),
                run_id_file=str(run_id_file),
            )
            try:
                subprocess.run(["bash", "-c", snippet], env=env, check=True)
                deadline = time.time() + 3.0
                warnings: list[str] = []
                while time.time() < deadline:
                    if log_file.exists():
                        warnings = [
                            ln for ln in log_file.read_text(encoding="utf-8").splitlines()
                            if "[vm-watchdog] WARNING:" in ln
                        ]
                        if len(warnings) >= 2:
                            break
                    time.sleep(0.04)

                self.assertGreaterEqual(len(warnings), 2)
                for w in warnings:
                    self.assertIn("test-sess-42", w)
                    self.assertIn("s elapsed", w)
                    self.assertIn("colab stop -s test-sess-42", w)
                self.assertIn("[vm-watchdog] WARNING:", mirror_log.read_text(encoding="utf-8"))
                self.assertFalse(unassign_marker.exists(), "Watchdog must never call unassign!")
                self.assertFalse(kill_marker.exists(), "Watchdog must never call kill!")
            finally:
                # Changing run_id causes the watchdog to exit cleanly on its own
                run_id_file.write_text("cleanup-stop\n", encoding="utf-8")
                time.sleep(0.15)

    def test_older_watchdog_exits_when_newer_run_id_written_and_never_kills_pid_files(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            unassign_marker = root / "unassign.called"
            kill_marker = root / "kill.called"
            run_id_file = root / "vm_watchdog.run_id"
            log_a = root / "watchdog_a.log"
            log_b = root / "watchdog_b.log"
            env = self._make_stub_env(root, unassign_marker, kill_marker)

            # Place a bogus PID file on disk to ensure startup never reads or kills PIDs from files
            (root / "vm_watchdog.pid").write_text("99999\n", encoding="utf-8")

            snippet_a = colab_phase_c_archive.build_overtime_watchdog_shell(
                cap_s=0.05,
                log_file=str(log_a),
                label="Run A",
                run_id="run-a-001",
                session="warm-sess-1",
                warn_interval_s=0.05,
                run_id_file=str(run_id_file),
            )
            snippet_b = colab_phase_c_archive.build_overtime_watchdog_shell(
                cap_s=10.0,
                log_file=str(log_b),
                label="Run B",
                run_id="run-b-002",
                session="warm-sess-1",
                warn_interval_s=0.1,
                run_id_file=str(run_id_file),
            )
            try:
                subprocess.run(["bash", "-c", snippet_a], env=env, check=True)
                deadline = time.time() + 3.0
                while time.time() < deadline:
                    if log_a.exists() and "[vm-watchdog] WARNING:" in log_a.read_text(encoding="utf-8"):
                        break
                    time.sleep(0.03)
                self.assertIn("run-a-001", log_a.read_text(encoding="utf-8"))

                # Starting Run B writes a newer run_id; Run A must exit on its own without any kill call
                subprocess.run(["bash", "-c", snippet_b], env=env, check=True)
                self.assertEqual(run_id_file.read_text(encoding="utf-8").strip(), "run-b-002")
                time.sleep(0.15)
                count_after_switch = len(log_a.read_text(encoding="utf-8").splitlines())
                time.sleep(0.25)
                self.assertEqual(
                    len(log_a.read_text(encoding="utf-8").splitlines()),
                    count_after_switch,
                    "Older watchdog kept logging after a newer run_id was written!",
                )
                self.assertFalse(kill_marker.exists(), "Watchdog startup must never kill a PID from a file!")
                self.assertFalse(unassign_marker.exists())
            finally:
                run_id_file.write_text("cleanup-stop\n", encoding="utf-8")

        with self.assertRaises(ValueError):
            colab_phase_c_archive.build_overtime_watchdog_shell(1, "/tmp/l", "x", run_id="bad\nid")


class TestColabV32Durability(unittest.TestCase):
    def _run_v32_main_scenario(
        self,
        *,
        quants: str = "Q5_K_M",
        post_checks_side_effect=None,
        dl_verify_fail: bool = False,
        monitor_run_ids: list[str | None] | None = None,
    ) -> tuple[int, str, list[str], dict, Path]:
        td = tempfile.TemporaryDirectory()
        self.addCleanup(td.cleanup)
        root = Path(td.name)
        archive_dir = root / "archive"
        archive_dir.mkdir()
        train_jsonl, val_jsonl, finetune_zip = root / "train.jsonl", root / "val.jsonl", root / "finetune.zip"
        train_jsonl.write_text('{"a":1}\n', encoding="utf-8")
        val_jsonl.write_text('{"a":2}\n', encoding="utf-8")
        finetune_zip.write_bytes(b"PK\x05\x06" + b"\x00" * 18)

        adapters_tar = _make_tar_bytes({"lightning_v32/best_lora/adapter_model.safetensors": b"adapter-weights"})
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
        rid_seq = list(monitor_run_ids) if monitor_run_ids is not None else ["v32-mon-run", "v32-mon-run"]

        def fake_read_rid(env, **kwargs):
            return rid_seq.pop(0) if rid_seq else None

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
                elif remote == "/content/v32_vm.rc":
                    local.write_text("0\n", encoding="utf-8")
                elif remote == "/content/work/lightning_v32_sha256.txt":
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

        def default_post_checks(out_dir, env, gguf_name=gguf_name, **kw):
            events.append(f"post_checks:{gguf_name}")
            return (
                True,
                {"device": "cuda_vm", "endpoint": "/v1/systemone", "n": 10, "agree": 10, "agreement": 1.0, "mean_abs_prob_diff": 0.005, "max_prob_diff": 0.01, "passed": True, "fail_reasons": []},
                [],
            )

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
            mock.patch.object(colab_v32_train, "acquire_a100_80gb", return_value=("NVIDIA A100-SXM4-80GB, 81920 MiB", False)),
            mock.patch.object(colab_v32_train.subprocess, "run", side_effect=fake_subproc_run),
            mock.patch.object(colab_v32_train, "download_and_verify", side_effect=fake_dl_verify),
            mock.patch.object(colab_v32_train, "check_min_free_gib", return_value=None),
            mock.patch.object(colab_phase_c_archive, "read_vm_watchdog_run_id", side_effect=fake_read_rid),
            mock.patch.object(colab_v32_train, "read_vm_watchdog_run_id", side_effect=fake_read_rid),
            mock.patch.object(colab_v32_train, "run_vm_post_checks_detached", side_effect=post_checks_side_effect or default_post_checks),
            mock.patch.object(colab_v32_train, "build_and_verify_manifest", side_effect=lambda a, m: (events.append("manifest"), recorded_meta.update(m))),
            mock.patch.object(colab_v32_train, "stop_session", side_effect=lambda r: events.append(f"stop:{r}")),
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
        self.assertEqual(
            events,
            [
                "download:lightning_v32_adapters_logs.tar.gz",
                "download:lightning_v32_imatrix.tar.gz",
                "download:attune-lightning-4b-v3.2-Q5_K_M.gguf",
                "post_checks:attune-lightning-4b-v3.2-Q5_K_M.gguf",
                "manifest",
                "stop:lightning_v32_verified",
            ],
        )
        self.assertTrue((out_dir / "attune-lightning-4b-v3.2-Q5_K_M.gguf").exists())

    def test_v32_monitor_only_does_not_release_when_run_id_changes_or_missing(self) -> None:
        for seq in (["run-old", "run-new"], [None, None]):
            with self.subTest(seq=seq):
                rc, out, events, _meta, _out_dir = self._run_v32_main_scenario(
                    quants="Q4_K_M", monitor_run_ids=seq
                )
                self.assertEqual(rc, 0)
                self.assertIn("refusing to release session", out)
                self.assertFalse(any(e.startswith("stop:") for e in events), f"Unexpected release: {events}")

    def test_download_failure_holds_gpu_without_releasing(self) -> None:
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

        rc, out, events, meta, out_dir = self._run_v32_main_scenario(quants="Q4_K_M", post_checks_side_effect=failing_post)
        self.assertEqual(rc, 9)
        self.assertIn("LIGHTNING_V32_POST_CHECKS_FAILED:", out)
        self.assertNotIn("LIGHTNING_V32_COMPLETE", out)
        self.assertTrue((out_dir / "attune-lightning-4b-v3.2-Q4_K_M.gguf").exists())
        self.assertIn("stop:lightning_v32_artifacts_verified_post_checks_failed", events)
        self.assertFalse(meta["lightning_v32"]["post_checks_passed"])

    def test_post_check_exception_keeps_artifacts_releases_gpu_and_exits_nonzero(self) -> None:
        def crashing_post(out_dir, env, gguf_name="attune-lightning-4b-v3.2-Q4_K_M.gguf", **kw):
            raise RuntimeError("parity runner crashed unexpectedly")

        rc, out, events, meta, out_dir = self._run_v32_main_scenario(quants="Q4_K_M", post_checks_side_effect=crashing_post)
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
            report = {"device": "cuda_vm", "endpoint": "/v1/systemone", "n": 10, "agree": 10, "agreement": 1.0, "mean_abs_prob_diff": 0.004, "max_prob_diff": 0.0123, "passed": True, "fail_reasons": []}
            report_bytes = json.dumps(report).encode("utf-8")
            report_sha = hashlib.sha256(report_bytes).hexdigest()
            calls: list[list[str]] = []
            rc_polls = {"n": 0}

            def fake_run(cmd, **kwargs):
                calls.append(cmd)
                if cmd[:2] == ["colab", "exec"]:
                    return subprocess.CompletedProcess(cmd, 0, stdout="PARITY_DETACHED_LAUNCH_OK\n", stderr="")
                if cmd[:2] == ["colab", "download"]:
                    remote, local = cmd[-2], Path(cmd[-1])
                    if remote == "/content/v32_parity.rc":
                        rc_polls["n"] += 1
                        if rc_polls["n"] == 1:
                            return subprocess.CompletedProcess(cmd, 1, stdout="", stderr="not ready")
                        local.write_text("0,0,0\n", encoding="utf-8")
                    elif remote == "/content/v32_parity.log":
                        local.write_text("ADAPTER_LOAD_OK: ok\nVM_PARITY_OK: 10/10\n", encoding="utf-8")
                    elif remote == "/content/v32_parity.sha256":
                        local.write_text(report_sha + "\n", encoding="utf-8")
                return subprocess.CompletedProcess(cmd, 0, stdout="", stderr="")

            def fake_dl_verify(remote, local, expected_sha, env):
                local.write_bytes(report_bytes)
                return expected_sha == report_sha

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
            self.assertEqual(errors, [])
            exec_calls = [c for c in calls if c[:2] == ["colab", "exec"]]
            self.assertEqual(len(exec_calls), 1)
            self.assertEqual(exec_calls[0][exec_calls[0].index("--timeout") + 1], "0")

    def test_detached_parity_failure_returns_errors(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            def fake_run(cmd, **kwargs):
                return subprocess.CompletedProcess(cmd, 1 if cmd[:2] == ["colab", "exec"] else 0, stdout="", stderr="err")
            with mock.patch.object(colab_v32_train.subprocess, "run", side_effect=fake_run):
                adapter_ok, summary, errors = colab_v32_train.run_vm_post_checks_detached(Path(td), {}, poll_interval_s=0.0)
            self.assertFalse(adapter_ok)
            self.assertEqual(summary, {})
            self.assertTrue(errors)

    def test_run_adapter_load_post_check_reports_nonzero_and_exception(self) -> None:
        with mock.patch.object(
            colab_phase_c_archive.subprocess, "run", return_value=subprocess.CompletedProcess(["colab"], 1, stdout="", stderr="oom")
        ):
            self.assertEqual(
                colab_phase_c_archive.run_adapter_load_post_check("E4B", "google/gemma-4-E4B-it", "/x", {}),
                (False, ["E4B adapter load check failed (rc=1)"]),
            )
        with mock.patch.object(colab_phase_c_archive.subprocess, "run", side_effect=RuntimeError("socket reset")):
            self.assertEqual(
                colab_phase_c_archive.run_adapter_load_post_check("Lightning", "h2oai/h2o-lightning-4b", "/x", {}),
                (False, ["Lightning adapter load check raised: socket reset"]),
            )

    def test_sibling_stage_b_train_post_check_failure_releases_gpu_and_exits_nonzero(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            archive_dir = root / "archive"
            archive_dir.mkdir()
            train_jsonl, val_jsonl, finetune_zip = root / "train.jsonl", root / "val.jsonl", root / "finetune.zip"
            train_jsonl.write_text('{"a":1}\n', encoding="utf-8")
            val_jsonl.write_text('{"a":2}\n', encoding="utf-8")
            finetune_zip.write_bytes(b"PK\x05\x06" + b"\x00" * 18)

            bundle_tar = _make_tar_bytes({"lightning_v31b/best_lora/adapter_model.safetensors": b"w"})
            gguf_bytes = b"GGUF-v31b"
            shas_txt = (
                f"{hashlib.sha256(bundle_tar).hexdigest()}  lightning_v31b_bundle.tar.gz\n"
                f"{hashlib.sha256(gguf_bytes).hexdigest()}  attune-lightning-4b-v3.1b-Q4_K_M.gguf\n"
            )
            real_run = subprocess.run
            events: list[str] = []

            def fake_run(cmd, **kwargs):
                if cmd[:2] == ["tar", "-xzf"]:
                    return real_run(cmd, **kwargs)
                if cmd[:2] == ["colab", "download"]:
                    Path(cmd[-1]).write_text(shas_txt, encoding="utf-8")
                return subprocess.CompletedProcess(cmd, 0, stdout="", stderr="")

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
                mock.patch.object(colab_stage_b_train, "download_and_verify", side_effect=lambda r, l, s, e: (l.write_bytes(bundle_tar if r.endswith(".tar.gz") else gguf_bytes), True)[1]),
                mock.patch.object(colab_stage_b_train, "check_min_free_gib", return_value=None),
                mock.patch.object(colab_stage_b_train, "run_adapter_load_post_check", return_value=(False, ["VM adapter load check raised: adapter OOM"])),
                mock.patch.object(colab_stage_b_train, "build_and_verify_manifest", side_effect=lambda a, m: events.append(f"manifest:{m['stage_b_lightning_v31b']['post_checks_passed']}")),
                mock.patch.object(colab_stage_b_train, "stop_session", side_effect=lambda r: events.append(f"stop:{r}")),
                contextlib.redirect_stdout(buf),
            ):
                rc = colab_stage_b_train.main()
            self.assertEqual(rc, 9)
            self.assertIn("STAGE_B_LIGHTNING_V31B_POST_CHECKS_FAILED:", buf.getvalue())
            self.assertNotIn("STAGE_B_LIGHTNING_V31B_COMPLETE", buf.getvalue())
            self.assertEqual(events, ["manifest:False", "stop:stage_b_v31b_artifacts_verified_post_checks_failed"])

    def test_stage_b_dev_only_hash_mismatch_holds_session_and_exits_nonzero(self) -> None:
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
                    if cmd[:2] == ["colab", "download"] and cmd[-2].endswith("teacher_dev_scores.sha256"):
                        Path(cmd[-1]).write_text(f"{good_sha}  teacher_dev_scores.json\n", encoding="utf-8")
                    return subprocess.CompletedProcess(cmd, 0, stdout="", stderr="")

                argv = [
                    "colab_stage_b_label.py",
                    "--repo-root", str(root),
                    "--out-dir", str(out_dir),
                    "--finetune-zip", str(finetune_zip),
                    "--export-bin", str(export_bin),
                    "--reuse-vm",
                    "--dev-only",
                ] + (["--keep-session"] if keep_session else [])
                with (
                    mock.patch.object(sys, "argv", argv),
                    mock.patch.object(colab_stage_b_label.subprocess, "run", side_effect=fake_subproc_run),
                    mock.patch.object(colab_stage_b_label, "run_remote_bash", return_value=0),
                    mock.patch.object(colab_phase_c_archive, "stream_download_resumable", side_effect=lambda r, l, max_attempts=10: (l.write_bytes(corrupt_json), (True, 10.0))[1]),
                    mock.patch.object(colab_stage_b_label, "stop_session") as m_stop,
                ):
                    rc = colab_stage_b_label.main()
                self.assertEqual(rc, 5)
                m_stop.assert_not_called()

    def test_stage_b_dev_only_hash_match_honors_keep_session(self) -> None:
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

                argv = [
                    "colab_stage_b_label.py",
                    "--repo-root", str(root),
                    "--out-dir", str(out_dir),
                    "--finetune-zip", str(finetune_zip),
                    "--export-bin", str(export_bin),
                    "--reuse-vm",
                    "--dev-only",
                ] + (["--keep-session"] if keep_session else [])
                with (
                    mock.patch.object(sys, "argv", argv),
                    mock.patch.object(colab_stage_b_label.subprocess, "run", side_effect=fake_subproc_run),
                    mock.patch.object(colab_stage_b_label, "run_remote_bash", return_value=0),
                    mock.patch.object(colab_phase_c_archive, "stream_download_resumable", side_effect=lambda r, l, max_attempts=10: (l.write_bytes(good_json), (True, 10.0))[1]),
                    mock.patch.object(colab_stage_b_label, "stop_session") as m_stop,
                ):
                    rc = colab_stage_b_label.main()
                self.assertEqual(rc, 0)
                if keep_session:
                    m_stop.assert_not_called()
                else:
                    m_stop.assert_called_once_with("stage_b_dev_only_done")

    def test_stage_b_monitor_only_release_guard_on_run_id_change(self) -> None:
        labels_tar = _make_tar_bytes({"live_map.jsonl": b'{"id":1}\n'})
        labels_sha = hashlib.sha256(labels_tar).hexdigest()
        real_run = subprocess.run

        for seq, expect_stop in (
            (["stage-b-1", "stage-b-1"], True),
            (["stage-b-1", "stage-b-2"], False),
            ([None, None], False),
        ):
            with self.subTest(seq=seq), tempfile.TemporaryDirectory() as td:
                root = Path(td)
                out_dir = root / "out"
                out_dir.mkdir()
                finetune_zip = root / "finetune.zip"
                finetune_zip.write_bytes(b"PK\x05\x06" + b"\x00" * 18)
                export_bin = root / "export-prompts"
                export_bin.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
                rids = list(seq)

                def fake_read_rid(env, **kwargs):
                    return rids.pop(0) if rids else None

                def fake_subproc_run(cmd, **kwargs):
                    if cmd[:2] == ["tar", "-xzf"]:
                        return real_run(cmd, **kwargs)
                    if cmd[:2] == ["colab", "download"]:
                        remote, local = cmd[-2], Path(cmd[-1])
                        if remote == "/content/work/stage_b_detached.log":
                            local.write_text("done\n", encoding="utf-8")
                        elif remote == "/content/work/stage_b_detached.rc":
                            local.write_text("0\n", encoding="utf-8")
                        elif remote == "/content/work/stage_b_sha256.txt":
                            local.write_text(f"{labels_sha}  stage_b_labels_final.tar.gz\n", encoding="utf-8")
                        else:
                            return subprocess.CompletedProcess(cmd, 1, stdout="", stderr="missing")
                    return subprocess.CompletedProcess(cmd, 0, stdout="", stderr="")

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
                    mock.patch.object(colab_stage_b_label, "download_and_verify", side_effect=lambda r, l, s, e: (l.write_bytes(labels_tar), True)[1]),
                    mock.patch.object(colab_phase_c_archive, "read_vm_watchdog_run_id", side_effect=fake_read_rid),
                    mock.patch.object(colab_stage_b_label, "read_vm_watchdog_run_id", side_effect=fake_read_rid),
                    mock.patch.object(colab_stage_b_label, "stop_session") as m_stop,
                    mock.patch.object(colab_stage_b_label.time, "sleep", return_value=None),
                ):
                    rc = colab_stage_b_label.main()
                self.assertEqual(rc, 0)
                if expect_stop:
                    m_stop.assert_called_once_with("stage_b_labels_ready_for_review")
                else:
                    m_stop.assert_not_called()

    def test_stage_b_generation_failure_after_partial_output_holds_session(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            out_dir = root / "out"
            out_dir.mkdir()
            finetune_zip = root / "finetune.zip"
            finetune_zip.write_bytes(b"PK\x05\x06" + b"\x00" * 18)
            export_bin = root / "export-prompts"
            export_bin.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")

            def fake_remote_bash(cmd, env, **kwargs):
                if "generate-stateful" in cmd:
                    # Simulate stage_b_dataset.py failing mid-run after writing partial corpus lines
                    return 1
                return 0

            argv = [
                "colab_stage_b_label.py",
                "--repo-root", str(root),
                "--out-dir", str(out_dir),
                "--finetune-zip", str(finetune_zip),
                "--export-bin", str(export_bin),
                "--skip-dev",
            ]
            buf = io.StringIO()
            with (
                mock.patch.object(sys, "argv", argv),
                mock.patch.object(colab_stage_b_label.subprocess, "run", return_value=subprocess.CompletedProcess(["colab"], 0, stdout="", stderr="")),
                mock.patch.object(colab_stage_b_label, "run_remote_bash", side_effect=fake_remote_bash),
                mock.patch.object(colab_stage_b_label, "stop_session") as m_stop,
                contextlib.redirect_stdout(buf),
            ):
                rc = colab_stage_b_label.main()
            self.assertEqual(rc, 1)
            self.assertIn(f"colab stop -s {colab_phase_c_archive.SESSION}", buf.getvalue())
            m_stop.assert_not_called()

    def test_failure_on_reused_session_holds_without_releasing(self) -> None:
        # 1. Stage B --reuse-vm failure holds without calling stop_session
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            out_dir = root / "out"
            out_dir.mkdir()
            finetune_zip = root / "finetune.zip"
            finetune_zip.write_bytes(b"PK\x05\x06" + b"\x00" * 18)
            export_bin = root / "export-prompts"
            export_bin.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")

            argv = [
                "colab_stage_b_label.py",
                "--repo-root", str(root),
                "--out-dir", str(out_dir),
                "--finetune-zip", str(finetune_zip),
                "--export-bin", str(export_bin),
                "--reuse-vm",
                "--skip-dev",
            ]
            buf = io.StringIO()
            with (
                mock.patch.object(sys, "argv", argv),
                mock.patch.object(colab_stage_b_label.subprocess, "run", return_value=subprocess.CompletedProcess(["colab"], 0, stdout="", stderr="")),
                mock.patch.object(colab_stage_b_label, "run_remote_bash", return_value=7),
                mock.patch.object(colab_stage_b_label, "stop_session") as m_stop,
                contextlib.redirect_stdout(buf),
            ):
                rc = colab_stage_b_label.main()
            self.assertEqual(rc, 7)
            self.assertIn(f"colab stop -s {colab_phase_c_archive.SESSION}", buf.getvalue())
            m_stop.assert_not_called()

        # 2. v3.2 existing/reused session with GPU < 75 GiB holds without calling stop_session
        def fake_existing_40gb(cmd, **kwargs):
            if cmd[:2] == ["colab", "sessions"]:
                return subprocess.CompletedProcess(cmd, 0, stdout=f"active: {colab_phase_c_archive.SESSION}\n", stderr="")
            if cmd[:2] == ["colab", "exec"]:
                return subprocess.CompletedProcess(cmd, 0, stdout="NVIDIA A100-SXM4-40GB, 40960 MiB\n", stderr="")
            return subprocess.CompletedProcess(cmd, 0, stdout="", stderr="")

        buf2 = io.StringIO()
        with (
            mock.patch.object(colab_v32_train.subprocess, "run", side_effect=fake_existing_40gb),
            mock.patch.object(colab_v32_train, "stop_session") as m_stop2,
            contextlib.redirect_stdout(buf2),
        ):
            with self.assertRaises(RuntimeError) as ctx:
                colab_v32_train.acquire_a100_80gb({})
        self.assertIn(f"colab stop -s {colab_phase_c_archive.SESSION}", str(ctx.exception))
        self.assertIn(f"colab stop -s {colab_phase_c_archive.SESSION}", buf2.getvalue())
        m_stop2.assert_not_called()

        # 3. v3.2 slow download probe holds on a reused session, releases only on a fresh session
        for is_fresh, expect_stop in ((False, False), (True, True)):
            with self.subTest(is_fresh=is_fresh), tempfile.TemporaryDirectory() as td:
                root = Path(td)
                archive_dir = root / "archive"
                archive_dir.mkdir()
                train_jsonl, val_jsonl, finetune_zip = root / "train.jsonl", root / "val.jsonl", root / "finetune.zip"
                train_jsonl.write_text('{"a":1}\n', encoding="utf-8")
                val_jsonl.write_text('{"a":2}\n', encoding="utf-8")
                finetune_zip.write_bytes(b"PK\x05\x06" + b"\x00" * 18)

                argv = [
                    "colab_v32_train.py",
                    "--repo-root", str(root),
                    "--archive-dir", str(archive_dir),
                    "--train-jsonl", str(train_jsonl),
                    "--val-jsonl", str(val_jsonl),
                    "--finetune-zip", str(finetune_zip),
                ]
                buf3 = io.StringIO()
                with (
                    mock.patch.object(sys, "argv", argv),
                    mock.patch.object(colab_v32_train.subprocess, "check_output", return_value="abc123def456\n"),
                    mock.patch.object(colab_v32_train, "acquire_a100_80gb", return_value=("NVIDIA A100-SXM4-80GB, 81920 MiB", is_fresh)),
                    mock.patch.object(colab_v32_train, "run_1gb_probe", return_value=1.2),
                    mock.patch.object(colab_v32_train, "stop_session") as m_stop3,
                    contextlib.redirect_stdout(buf3),
                ):
                    rc = colab_v32_train.main()
                self.assertEqual(rc, 6)
                if expect_stop:
                    m_stop3.assert_called_once_with("v32_probe_too_slow")
                else:
                    m_stop3.assert_not_called()
                    self.assertIn(f"colab stop -s {colab_phase_c_archive.SESSION}", buf3.getvalue())

        # 4. Stage B train setup failure on reused session holds without calling stop_session
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            archive_dir = root / "archive"
            archive_dir.mkdir()
            train_jsonl, val_jsonl, finetune_zip = root / "train.jsonl", root / "val.jsonl", root / "finetune.zip"
            train_jsonl.write_text('{"a":1}\n', encoding="utf-8")
            val_jsonl.write_text('{"a":2}\n', encoding="utf-8")
            finetune_zip.write_bytes(b"PK\x05\x06" + b"\x00" * 18)

            argv = [
                "colab_stage_b_train.py",
                "--repo-root", str(root),
                "--archive-dir", str(archive_dir),
                "--train-jsonl", str(train_jsonl),
                "--val-jsonl", str(val_jsonl),
                "--finetune-zip", str(finetune_zip),
            ]
            buf4 = io.StringIO()
            with (
                mock.patch.object(sys, "argv", argv),
                mock.patch.object(colab_stage_b_train.subprocess, "check_output", return_value="deadbeef\n"),
                mock.patch.object(colab_stage_b_train.subprocess, "run", return_value=subprocess.CompletedProcess(["colab"], 0, stdout="", stderr="")),
                mock.patch.object(colab_stage_b_train, "run_remote_bash", return_value=2),
                mock.patch.object(colab_stage_b_train, "stop_session") as m_stop4,
                contextlib.redirect_stdout(buf4),
            ):
                rc = colab_stage_b_train.main()
            self.assertEqual(rc, 2)
            self.assertIn(f"colab stop -s {colab_phase_c_archive.SESSION}", buf4.getvalue())
            m_stop4.assert_not_called()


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
