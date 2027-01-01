#!/usr/bin/env python3
"""Select which GitHub Actions CI or pre-release macOS jobs should run.

Implements Attune's CI policy:
- Non-main branch pushes: Linux and Windows jobs (or Quick checks only for
  strictly docs-only changes compared against main).
- Main pushes: skip when this exact commit already passed the required jobs in
  ci.yml; otherwise (including on any API lookup error) run them.
- Nightly schedule (on main): run the hosted macOS job only if main has not
  already passed the hosted macOS job on this exact commit (or on API error).
- Manual workflow_dispatch: run the full matrix (or macOS only if requested).
- Release tag pushes (--mode release-macos): run hosted macOS tests unless this
  exact commit already passed hosted macOS tests in ci.yml or release.yml.
"""

from __future__ import annotations

import argparse
import dataclasses
import json
import os
import posixpath
import subprocess
import sys
import urllib.error
import urllib.parse
import urllib.request
from typing import Any

CI_WORKFLOW_FILE = "ci.yml"
RELEASE_WORKFLOW_FILE = "release.yml"

QUICK_CHECK_JOB = "Quick checks (Linux)"
LINUX_GPU_JOB = "Linux GPU and goldens"
LINUX_MODEL_JOB = "Linux speech and speaker models"
WINDOWS_JOB = "Windows"
MACOS_JOB = "macOS"
RELEASE_MACOS_TEST_JOB = "macOS tests"

LINUX_WINDOWS_JOBS: tuple[str, ...] = (
    QUICK_CHECK_JOB,
    LINUX_GPU_JOB,
    LINUX_MODEL_JOB,
    WINDOWS_JOB,
)

ZERO_SHA = "0" * 40
RUNS_PER_PAGE = 100

# Strictly allowlisted root documentation files. Never include LICENSE,
# THIRD_PARTY_NOTICES.md, or anything packaged, compiled, or read by a test.
DOCS_ONLY_ROOT_FILES = frozenset({"AGENTS.md", "README.md"})
DOCS_ONLY_EXTENSIONS = frozenset({".md", ".txt", ".png", ".jpg", ".jpeg", ".svg", ".webp"})


@dataclasses.dataclass(frozen=True)
class Plan:
    run_checks: bool
    run_linux_gpu: bool
    run_linux_model: bool
    run_windows: bool
    run_macos: bool
    docs_only: bool
    reason: str
    reused_run_id: int | None = None
    reused_run_url: str | None = None

    def outputs(self) -> dict[str, str]:
        return {
            "run_checks": "true" if self.run_checks else "false",
            "run_linux_gpu": "true" if self.run_linux_gpu else "false",
            "run_linux_model": "true" if self.run_linux_model else "false",
            "run_windows": "true" if self.run_windows else "false",
            "run_macos": "true" if self.run_macos else "false",
            "docs_only": "true" if self.docs_only else "false",
            "reason": self.reason,
        }


def is_doc_path(raw_path: str) -> bool:
    """Return True only for paths guaranteed not to be compiled, packaged, or tested."""
    if not raw_path or "\x00" in raw_path:
        return False
    # Normalize slashes and reject absolute or parent-traversal paths.
    path = raw_path.replace("\\", "/")
    if path.startswith("/"):
        return False
    normalized = posixpath.normpath(path)
    if normalized in (".", "..") or normalized.startswith("../"):
        return False

    if normalized in DOCS_ONLY_ROOT_FILES:
        return True

    if normalized.startswith("docs/"):
        _, ext = posixpath.splitext(normalized)
        return ext.lower() in DOCS_ONLY_EXTENSIONS

    return False


def is_docs_only(changed_files: list[str] | None) -> bool:
    """Conservatively classify a file list as docs-only.

    An empty or unknown (None) list is never treated as docs-only.
    """
    if not changed_files:
        return False
    return all(is_doc_path(p) for p in changed_files)


def is_valid_nonzero_sha(value: str | None) -> bool:
    if not value or len(value) != 40 or value == ZERO_SHA:
        return False
    return all(c in "0123456789abcdefABCDEF" for c in value)


def run_git(args: list[str], cwd: str | None = None) -> subprocess.CompletedProcess[bytes]:
    return subprocess.run(
        ["git", *args],
        cwd=cwd,
        check=False,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )


def changed_files_against_main(
    *,
    ref: str,
    sha: str,
    before: str | None,
    base_ref: str = "origin/main",
    cwd: str | None = None,
) -> tuple[list[str] | None, str]:
    """Compute changed files conservatively.

    For non-main branches, compares merge-base(origin/main, HEAD)..HEAD so
    earlier unmerged code commits on the branch are never hidden by a docs-only
    push on top. For main, compares before..sha when before is a valid ancestor.
    """
    if ref == "refs/heads/main":
        if not is_valid_nonzero_sha(before):
            return None, "missing or zero push-before SHA on main"
        assert before is not None
        anc = run_git(["merge-base", "--is-ancestor", before, sha], cwd=cwd)
        if anc.returncode != 0:
            return None, f"before SHA {before[:12]} is not an ancestor of {sha[:12]}"
        diff = run_git(["diff", "--name-only", "-z", f"{before}..{sha}"], cwd=cwd)
        if diff.returncode != 0:
            err = diff.stderr.decode("utf-8", errors="replace").strip()
            return None, f"git diff {before[:12]}..{sha[:12]} failed: {err}"
        files = [p for p in diff.stdout.decode("utf-8", errors="surrogateescape").split("\x00") if p]
        return files, f"{before[:12]}..{sha[:12]}"

    mb = run_git(["merge-base", base_ref, sha], cwd=cwd)
    if mb.returncode != 0:
        err = mb.stderr.decode("utf-8", errors="replace").strip()
        return None, f"git merge-base {base_ref} {sha[:12]} failed: {err}"
    merge_base = mb.stdout.decode("utf-8", errors="replace").strip()
    if not is_valid_nonzero_sha(merge_base):
        return None, f"unexpected merge-base output: {merge_base!r}"
    diff = run_git(["diff", "--name-only", "-z", f"{merge_base}..{sha}"], cwd=cwd)
    if diff.returncode != 0:
        err = diff.stderr.decode("utf-8", errors="replace").strip()
        return None, f"git diff {merge_base[:12]}..{sha[:12]} failed: {err}"
    files = [p for p in diff.stdout.decode("utf-8", errors="surrogateescape").split("\x00") if p]
    return files, f"{merge_base[:12]}..{sha[:12]} (against {base_ref})"


class GitHubClient:
    def __init__(self, repo: str, token: str) -> None:
        self.repo = repo
        self.token = token

    def request(self, method: str, path: str) -> Any:
        url = f"https://api.github.com{path}"
        headers = {
            "Accept": "application/vnd.github+json",
            "X-GitHub-Api-Version": "2022-11-28",
            "User-Agent": "attune-ci-decide",
        }
        if self.token:
            headers["Authorization"] = f"Bearer {self.token}"
        req = urllib.request.Request(url, method=method, headers=headers)
        try:
            with urllib.request.urlopen(req, timeout=30) as resp:
                raw = resp.read()
                if not raw:
                    return None
                return json.loads(raw.decode("utf-8"))
        except urllib.error.HTTPError as err:
            body = err.read().decode("utf-8", errors="replace")
            raise RuntimeError(f"GitHub API {method} {path} failed ({err.code}): {body}") from err

    def list_workflow_runs_for_sha(
        self,
        workflow_file: str,
        head_sha: str,
        per_page: int = RUNS_PER_PAGE,
    ) -> list[dict[str, Any]]:
        # Omit status=completed: GitHub's filtered runs endpoint can drop
        # re-run runs; we filter status/conclusion locally.
        query = urllib.parse.urlencode({"head_sha": head_sha, "per_page": per_page})
        data = self.request(
            "GET",
            f"/repos/{self.repo}/actions/workflows/{workflow_file}/runs?{query}",
        )
        return list(data.get("workflow_runs") or [])

    def list_run_jobs(self, run_id: int) -> list[dict[str, Any]]:
        data = self.request(
            "GET",
            f"/repos/{self.repo}/actions/runs/{run_id}/jobs?per_page=100",
        )
        return list(data.get("jobs") or [])


def jobs_passed(jobs: list[dict[str, Any]], required_jobs: tuple[str, ...]) -> bool:
    """Return True iff every required job completed with conclusion == 'success'.

    Skipped, cancelled, neutral, or missing jobs never count as passed.
    """
    passed_names = {
        str(job.get("name"))
        for job in jobs
        if job.get("status") == "completed" and job.get("conclusion") == "success"
    }
    return all(req in passed_names for req in required_jobs)


def find_passing_run(
    client: GitHubClient,
    *,
    workflow_file: str,
    head_sha: str,
    required_jobs: tuple[str, ...],
    current_run_id: int | None,
    prefer_oldest_schedule: bool = False,
) -> dict[str, Any] | None:
    """Find a completed, successful workflow run for head_sha that passed required_jobs."""
    runs = client.list_workflow_runs_for_sha(workflow_file, head_sha)
    eligible: list[dict[str, Any]] = []
    for run in runs:
        run_id = run.get("id")
        if current_run_id is not None and run_id == current_run_id:
            continue
        if run.get("head_sha") != head_sha:
            continue
        if run.get("status") != "completed" or run.get("conclusion") != "success":
            continue
        eligible.append(run)

    if prefer_oldest_schedule:
        # When main is unchanged for many nights, the first passing nightly run
        # is the oldest successful schedule run; inspect it before newer skipped
        # nightly runs to avoid extra API calls.
        schedule_runs = [r for r in eligible if r.get("event") == "schedule"]
        other_runs = [r for r in eligible if r.get("event") != "schedule"]
        ordered = list(reversed(schedule_runs)) + other_runs
    else:
        ordered = eligible

    for run in ordered:
        run_id = int(run["id"])
        jobs = client.list_run_jobs(run_id)
        if jobs_passed(jobs, required_jobs):
            return run
    return None


def decide_ci(
    *,
    event_name: str,
    ref: str,
    sha: str,
    changed_files: list[str] | None,
    diff_note: str,
    client: GitHubClient | None,
    current_run_id: int | None,
    macos_only: bool = False,
) -> Plan:
    if event_name == "workflow_dispatch":
        if macos_only:
            return Plan(
                run_checks=False,
                run_linux_gpu=False,
                run_linux_model=False,
                run_windows=False,
                run_macos=True,
                docs_only=False,
                reason="Manual workflow_dispatch (macos_only): running hosted macOS job.",
            )
        return Plan(
            run_checks=True,
            run_linux_gpu=True,
            run_linux_model=True,
            run_windows=True,
            run_macos=True,
            docs_only=False,
            reason="Manual workflow_dispatch: running Linux, Windows, and hosted macOS jobs.",
        )

    if event_name == "schedule":
        if client is None:
            return Plan(
                run_checks=False,
                run_linux_gpu=False,
                run_linux_model=False,
                run_windows=False,
                run_macos=True,
                docs_only=False,
                reason="Nightly schedule: GitHub API client unavailable; running hosted macOS job conservatively.",
            )
        try:
            passing = find_passing_run(
                client,
                workflow_file=CI_WORKFLOW_FILE,
                head_sha=sha,
                required_jobs=(MACOS_JOB,),
                current_run_id=current_run_id,
                prefer_oldest_schedule=True,
            )
        except Exception as err:  # noqa: BLE001 — fail open to running tests on any API error
            return Plan(
                run_checks=False,
                run_linux_gpu=False,
                run_linux_model=False,
                run_windows=False,
                run_macos=True,
                docs_only=False,
                reason=f"Nightly schedule: lookup failed ({err}); running hosted macOS job conservatively.",
            )
        if passing is not None:
            rid = int(passing["id"])
            url = str(passing.get("html_url") or "")
            return Plan(
                run_checks=False,
                run_linux_gpu=False,
                run_linux_model=False,
                run_windows=False,
                run_macos=False,
                docs_only=False,
                reason=f"Nightly schedule: main ({sha[:12]}) unchanged since passing hosted macOS run #{rid}; skipping.",
                reused_run_id=rid,
                reused_run_url=url or None,
            )
        return Plan(
            run_checks=False,
            run_linux_gpu=False,
            run_linux_model=False,
            run_windows=False,
            run_macos=True,
            docs_only=False,
            reason=f"Nightly schedule: main ({sha[:12]}) has no passing hosted macOS run yet; running macOS job.",
        )

    # Default / push event.
    docs = is_docs_only(changed_files)
    required_jobs = (QUICK_CHECK_JOB,) if docs else LINUX_WINDOWS_JOBS

    if ref == "refs/heads/main":
        if client is None:
            return Plan(
                run_checks=True,
                run_linux_gpu=not docs,
                run_linux_model=not docs,
                run_windows=not docs,
                run_macos=False,
                docs_only=docs,
                reason=f"Push to main ({diff_note}): GitHub API client unavailable; running required jobs conservatively.",
            )
        try:
            passing = find_passing_run(
                client,
                workflow_file=CI_WORKFLOW_FILE,
                head_sha=sha,
                required_jobs=required_jobs,
                current_run_id=current_run_id,
            )
        except Exception as err:  # noqa: BLE001 — never skip because of an API error
            return Plan(
                run_checks=True,
                run_linux_gpu=not docs,
                run_linux_model=not docs,
                run_windows=not docs,
                run_macos=False,
                docs_only=docs,
                reason=f"Push to main ({diff_note}): lookup failed ({err}); running required jobs conservatively.",
            )
        if passing is not None:
            rid = int(passing["id"])
            url = str(passing.get("html_url") or "")
            job_desc = "Quick checks (Linux)" if docs else "Linux and Windows jobs"
            return Plan(
                run_checks=False,
                run_linux_gpu=False,
                run_linux_model=False,
                run_windows=False,
                run_macos=False,
                docs_only=docs,
                reason=f"Push to main: commit {sha[:12]} already passed required {job_desc} in CI run #{rid}; skipping rerun.",
                reused_run_id=rid,
                reused_run_url=url or None,
            )
        if docs:
            return Plan(
                run_checks=True,
                run_linux_gpu=False,
                run_linux_model=False,
                run_windows=False,
                run_macos=False,
                docs_only=True,
                reason=f"Push to main: docs-only change ({diff_note}) has no passing Quick checks run for {sha[:12]}; running Quick checks (Linux).",
            )
        return Plan(
            run_checks=True,
            run_linux_gpu=True,
            run_linux_model=True,
            run_windows=True,
            run_macos=False,
            docs_only=False,
            reason=f"Push to main: commit {sha[:12]} has not passed required Linux and Windows jobs ({diff_note}); running them.",
        )

    # Non-main branch push.
    if docs:
        count = len(changed_files or [])
        return Plan(
            run_checks=True,
            run_linux_gpu=False,
            run_linux_model=False,
            run_windows=False,
            run_macos=False,
            docs_only=True,
            reason=f"Docs-only branch change ({count} file(s) in {diff_note}): running Quick checks (Linux) only.",
        )
    return Plan(
        run_checks=True,
        run_linux_gpu=True,
        run_linux_model=True,
        run_windows=True,
        run_macos=False,
        docs_only=False,
        reason=f"Branch push ({diff_note}): running Linux and Windows jobs (macOS checked locally via scripts/signoff).",
    )


def decide_release_macos(
    *,
    event_name: str,
    ref: str,
    sha: str,
    client: GitHubClient | None,
    current_run_id: int | None,
) -> Plan:
    if event_name != "push" or not ref.startswith("refs/tags/v"):
        return Plan(
            run_checks=False,
            run_linux_gpu=False,
            run_linux_model=False,
            run_windows=False,
            run_macos=False,
            docs_only=False,
            reason="On-demand Release dispatch (not publishing a v* tag): skipping hosted macOS test job.",
        )

    if client is None:
        return Plan(
            run_checks=False,
            run_linux_gpu=False,
            run_linux_model=False,
            run_windows=False,
            run_macos=True,
            docs_only=False,
            reason=f"Release tag {ref}: GitHub API client unavailable; running hosted macOS tests conservatively.",
        )

    try:
        passing = find_passing_run(
            client,
            workflow_file=CI_WORKFLOW_FILE,
            head_sha=sha,
            required_jobs=(MACOS_JOB,),
            current_run_id=current_run_id,
            prefer_oldest_schedule=True,
        )
        if passing is None:
            passing = find_passing_run(
                client,
                workflow_file=RELEASE_WORKFLOW_FILE,
                head_sha=sha,
                required_jobs=(RELEASE_MACOS_TEST_JOB,),
                current_run_id=current_run_id,
            )
    except Exception as err:  # noqa: BLE001 — never skip release macOS tests on API error
        return Plan(
            run_checks=False,
            run_linux_gpu=False,
            run_linux_model=False,
            run_windows=False,
            run_macos=True,
            docs_only=False,
            reason=f"Release tag {ref}: lookup failed ({err}); running hosted macOS tests conservatively.",
        )

    if passing is not None:
        rid = int(passing["id"])
        url = str(passing.get("html_url") or "")
        return Plan(
            run_checks=False,
            run_linux_gpu=False,
            run_linux_model=False,
            run_windows=False,
            run_macos=False,
            docs_only=False,
            reason=f"Release commit {sha[:12]} already passed hosted macOS tests in run #{rid}; skipping duplicate run.",
            reused_run_id=rid,
            reused_run_url=url or None,
        )

    return Plan(
        run_checks=False,
        run_linux_gpu=False,
        run_linux_model=False,
        run_windows=False,
        run_macos=True,
        docs_only=False,
        reason=f"Release commit {sha[:12]} has no passing hosted macOS test run yet; running macOS tests before publish.",
    )


def write_github_output(path: str, values: dict[str, str]) -> None:
    with open(path, "a", encoding="utf-8") as fh:
        for key, value in values.items():
            clean = value.replace("\r", " ").replace("\n", " ")
            fh.write(f"{key}={clean}\n")


def write_step_summary(path: str, plan: Plan, *, mode: str) -> None:
    title = "Pre-release macOS test selection" if mode == "release-macos" else "CI job selection"
    lines = [f"### {title}", "", plan.reason, ""]
    if plan.reused_run_url:
        lines.append(f"Verified passing run: {plan.reused_run_url}")
        lines.append("")
    if mode == "release-macos":
        selected = [("macOS tests", plan.run_macos)]
    else:
        selected = [
            (QUICK_CHECK_JOB, plan.run_checks),
            (LINUX_GPU_JOB, plan.run_linux_gpu),
            (LINUX_MODEL_JOB, plan.run_linux_model),
            (WINDOWS_JOB, plan.run_windows),
            (MACOS_JOB, plan.run_macos),
        ]
    lines.append("| Job | Action |")
    lines.append("| --- | --- |")
    for name, will_run in selected:
        lines.append(f"| {name} | {'run' if will_run else 'skip'} |")
    lines.append("")
    with open(path, "a", encoding="utf-8") as fh:
        fh.write("\n".join(lines))


def run_self_test() -> int:
    sha_a = "a" * 40
    sha_b = "b" * 40

    class FakeGitHubClient(GitHubClient):
        def __init__(
            self,
            *,
            runs_by_wf: dict[str, list[dict[str, Any]]] | None = None,
            jobs_by_run: dict[int, list[dict[str, Any]]] | None = None,
            fail_with: Exception | None = None,
        ) -> None:
            super().__init__("example/repo", "fake-token")
            self.runs_by_wf = runs_by_wf or {}
            self.jobs_by_run = jobs_by_run or {}
            self.fail_with = fail_with
            self.job_fetches: list[int] = []

        def list_workflow_runs_for_sha(
            self,
            workflow_file: str,
            head_sha: str,
            per_page: int = RUNS_PER_PAGE,
        ) -> list[dict[str, Any]]:
            if self.fail_with is not None:
                raise self.fail_with
            return [
                r
                for r in self.runs_by_wf.get(workflow_file, [])
                if r.get("head_sha") == head_sha
            ]

        def list_run_jobs(self, run_id: int) -> list[dict[str, Any]]:
            if self.fail_with is not None:
                raise self.fail_with
            self.job_fetches.append(run_id)
            return list(self.jobs_by_run.get(run_id, []))

    def make_job(name: str, conclusion: str = "success", status: str = "completed") -> dict[str, Any]:
        return {"name": name, "status": status, "conclusion": conclusion}

    def make_run(
        run_id: int,
        *,
        head_sha: str = sha_a,
        event: str = "push",
        status: str = "completed",
        conclusion: str | None = "success",
    ) -> dict[str, Any]:
        return {
            "id": run_id,
            "head_sha": head_sha,
            "event": event,
            "status": status,
            "conclusion": conclusion,
            "html_url": f"https://github.com/example/repo/actions/runs/{run_id}",
        }

    all_lw_jobs = [make_job(name) for name in LINUX_WINDOWS_JOBS]
    all_lw_plus_skipped_mac = [*all_lw_jobs, make_job(MACOS_JOB, "skipped")]

    checks: list[tuple[str, bool, str]] = []

    # 1. Path classification tests (conservative docs-only allowlist).
    checks.append(("AGENTS.md + docs/ is docs-only", is_docs_only(["AGENTS.md", "README.md", "docs/architecture.md", "docs/adr/0001-rust-and-rune.md", "docs/assets/live-map-dark.png"]), "expected True"))
    checks.append(("empty diff is NOT docs-only", not is_docs_only([]), "expected False"))
    checks.append(("unknown (None) diff is NOT docs-only", not is_docs_only(None), "expected False"))
    checks.append(("THIRD_PARTY_NOTICES.md is NOT docs-only", not is_docs_only(["THIRD_PARTY_NOTICES.md"]), "packaged + tested"))
    checks.append(("LICENSE is NOT docs-only", not is_docs_only(["LICENSE"]), "packaged"))
    checks.append(("notices/hex.md is NOT docs-only", not is_docs_only(["notices/hex.md"]), "read by third-party-notices.py"))
    checks.append(("golden markdown in crates/ is NOT docs-only", not is_docs_only(["crates/attune-cli/tests/golden/export.md"]), "read by test"))
    checks.append(("fixture markdown in crates/ is NOT docs-only", not is_docs_only(["crates/attune-core/tests/fixtures/import/standup.md"]), "read by test"))
    checks.append(("vendor markdown is NOT docs-only", not is_docs_only(["vendor/README.md"]), "vendored"))
    checks.append(("mixed docs + rust is NOT docs-only", not is_docs_only(["README.md", "crates/attune-core/src/lib.rs"]), "mixed"))
    checks.append(("workflow file is NOT docs-only", not is_docs_only([".github/workflows/ci.yml"]), "CI config"))
    checks.append(("traversal path docs/../Cargo.toml is NOT docs-only", not is_docs_only(["docs/../Cargo.toml"]), "traversal"))

    # 2. Branch push decisions.
    p_branch_code = decide_ci(
        event_name="push",
        ref="refs/heads/mlh/feature",
        sha=sha_a,
        changed_files=["README.md", "crates/attune-core/src/lib.rs"],
        diff_note="base..head",
        client=None,
        current_run_id=10,
    )
    checks.append((
        "branch push with mixed changes runs Linux + Windows, skips macOS",
        p_branch_code.run_checks
        and p_branch_code.run_linux_gpu
        and p_branch_code.run_linux_model
        and p_branch_code.run_windows
        and not p_branch_code.run_macos
        and not p_branch_code.docs_only,
        str(p_branch_code),
    ))

    p_branch_docs = decide_ci(
        event_name="push",
        ref="refs/heads/mlh/docs",
        sha=sha_a,
        changed_files=["AGENTS.md", "docs/architecture.md"],
        diff_note="base..head",
        client=None,
        current_run_id=11,
    )
    checks.append((
        "branch push with docs-only runs Quick checks only",
        p_branch_docs.run_checks
        and not p_branch_docs.run_linux_gpu
        and not p_branch_docs.run_linux_model
        and not p_branch_docs.run_windows
        and not p_branch_docs.run_macos
        and p_branch_docs.docs_only,
        str(p_branch_docs),
    ))

    # 3. Push to main: already passed on branch -> skip all.
    client_passed = FakeGitHubClient(
        runs_by_wf={CI_WORKFLOW_FILE: [make_run(201, head_sha=sha_a)]},
        jobs_by_run={201: all_lw_plus_skipped_mac},
    )
    p_main_passed = decide_ci(
        event_name="push",
        ref="refs/heads/main",
        sha=sha_a,
        changed_files=["crates/attune-core/src/lib.rs"],
        diff_note="before..after",
        client=client_passed,
        current_run_id=202,
    )
    checks.append((
        "main push skips when exact commit already passed Linux + Windows",
        not any([
            p_main_passed.run_checks,
            p_main_passed.run_linux_gpu,
            p_main_passed.run_linux_model,
            p_main_passed.run_windows,
            p_main_passed.run_macos,
        ])
        and p_main_passed.reused_run_id == 201,
        str(p_main_passed),
    ))

    # 4. Push to main: docs-only commit that already passed Quick checks -> skip all.
    client_docs_passed = FakeGitHubClient(
        runs_by_wf={CI_WORKFLOW_FILE: [make_run(210, head_sha=sha_a)]},
        jobs_by_run={210: [make_job(QUICK_CHECK_JOB), make_job(WINDOWS_JOB, "skipped")]},
    )
    p_main_docs_passed = decide_ci(
        event_name="push",
        ref="refs/heads/main",
        sha=sha_a,
        changed_files=["docs/architecture.md"],
        diff_note="before..after",
        client=client_docs_passed,
        current_run_id=211,
    )
    checks.append((
        "main push docs-only skips when Quick checks already passed",
        not p_main_docs_passed.run_checks and p_main_docs_passed.docs_only and p_main_docs_passed.reused_run_id == 210,
        str(p_main_docs_passed),
    ))

    # 5. Push to main: code commit whose prior run only passed Quick checks (others skipped) -> MUST RUN!
    p_main_skipped_not_passed = decide_ci(
        event_name="push",
        ref="refs/heads/main",
        sha=sha_a,
        changed_files=["crates/attune-core/src/lib.rs"],
        diff_note="before..after",
        client=client_docs_passed,
        current_run_id=212,
    )
    checks.append((
        "main push does NOT treat skipped jobs as passed",
        p_main_skipped_not_passed.run_checks
        and p_main_skipped_not_passed.run_linux_gpu
        and p_main_skipped_not_passed.run_linux_model
        and p_main_skipped_not_passed.run_windows
        and not p_main_skipped_not_passed.run_macos,
        str(p_main_skipped_not_passed),
    ))

    # 6. Push to main: no prior passing run -> run Linux + Windows.
    client_empty = FakeGitHubClient(runs_by_wf={CI_WORKFLOW_FILE: []})
    p_main_untested = decide_ci(
        event_name="push",
        ref="refs/heads/main",
        sha=sha_a,
        changed_files=["crates/attune-core/src/lib.rs"],
        diff_note="before..after",
        client=client_empty,
        current_run_id=220,
    )
    checks.append((
        "main push runs Linux + Windows when commit has not passed",
        p_main_untested.run_checks
        and p_main_untested.run_linux_gpu
        and p_main_untested.run_linux_model
        and p_main_untested.run_windows
        and not p_main_untested.run_macos,
        str(p_main_untested),
    ))

    # 7. Push to main: API error -> never skip!
    client_err = FakeGitHubClient(fail_with=RuntimeError("503 Service Unavailable"))
    p_main_err = decide_ci(
        event_name="push",
        ref="refs/heads/main",
        sha=sha_a,
        changed_files=["crates/attune-core/src/lib.rs"],
        diff_note="before..after",
        client=client_err,
        current_run_id=230,
    )
    checks.append((
        "main push runs Linux + Windows on API lookup error",
        p_main_err.run_checks
        and p_main_err.run_linux_gpu
        and p_main_err.run_linux_model
        and p_main_err.run_windows
        and not p_main_err.run_macos,
        str(p_main_err),
    ))

    # 8. Nightly schedule: main unchanged since last passing nightly Mac run -> skip!
    # Put 2 newer skipped nightly runs before the older passing one to verify oldest-first efficiency.
    client_nightly_unchanged = FakeGitHubClient(
        runs_by_wf={
            CI_WORKFLOW_FILE: [
                make_run(303, head_sha=sha_a, event="schedule"),
                make_run(302, head_sha=sha_a, event="schedule"),
                make_run(301, head_sha=sha_a, event="schedule"),
            ]
        },
        jobs_by_run={
            303: [make_job(MACOS_JOB, "skipped")],
            302: [make_job(MACOS_JOB, "skipped")],
            301: [make_job(MACOS_JOB, "success")],
        },
    )
    p_nightly_skip = decide_ci(
        event_name="schedule",
        ref="refs/heads/main",
        sha=sha_a,
        changed_files=None,
        diff_note="schedule",
        client=client_nightly_unchanged,
        current_run_id=304,
    )
    checks.append((
        "nightly schedule skips when main unchanged since last passing nightly Mac run (and checks oldest first)",
        not p_nightly_skip.run_macos
        and not p_nightly_skip.run_checks
        and p_nightly_skip.reused_run_id == 301
        and client_nightly_unchanged.job_fetches == [301],
        f"{p_nightly_skip}, fetches={client_nightly_unchanged.job_fetches}",
    ))

    # 9. Nightly schedule: main changed (new SHA) -> runs macOS only.
    p_nightly_changed = decide_ci(
        event_name="schedule",
        ref="refs/heads/main",
        sha=sha_b,
        changed_files=None,
        diff_note="schedule",
        client=client_nightly_unchanged,
        current_run_id=305,
    )
    checks.append((
        "nightly schedule runs macOS only when main changed",
        p_nightly_changed.run_macos
        and not p_nightly_changed.run_checks
        and not p_nightly_changed.run_windows,
        str(p_nightly_changed),
    ))

    # 10. Nightly schedule: previous nightly failed -> runs macOS again.
    client_nightly_failed = FakeGitHubClient(
        runs_by_wf={CI_WORKFLOW_FILE: [make_run(310, head_sha=sha_a, event="schedule", conclusion="failure")]},
        jobs_by_run={310: [make_job(MACOS_JOB, "failure")]},
    )
    p_nightly_retry = decide_ci(
        event_name="schedule",
        ref="refs/heads/main",
        sha=sha_a,
        changed_files=None,
        diff_note="schedule",
        client=client_nightly_failed,
        current_run_id=311,
    )
    checks.append((
        "nightly schedule runs macOS when prior nightly failed",
        p_nightly_retry.run_macos,
        str(p_nightly_retry),
    ))

    # 11. Nightly schedule: API error -> runs macOS conservatively.
    p_nightly_err = decide_ci(
        event_name="schedule",
        ref="refs/heads/main",
        sha=sha_a,
        changed_files=None,
        diff_note="schedule",
        client=client_err,
        current_run_id=312,
    )
    checks.append((
        "nightly schedule runs macOS on API lookup error",
        p_nightly_err.run_macos,
        str(p_nightly_err),
    ))

    # 12. Manual workflow_dispatch: full matrix vs macos_only.
    p_dispatch_all = decide_ci(
        event_name="workflow_dispatch",
        ref="refs/heads/mlh/feature",
        sha=sha_a,
        changed_files=None,
        diff_note="dispatch",
        client=None,
        current_run_id=401,
        macos_only=False,
    )
    checks.append((
        "workflow_dispatch runs full matrix including macOS",
        all([
            p_dispatch_all.run_checks,
            p_dispatch_all.run_linux_gpu,
            p_dispatch_all.run_linux_model,
            p_dispatch_all.run_windows,
            p_dispatch_all.run_macos,
        ]),
        str(p_dispatch_all),
    ))

    p_dispatch_mac = decide_ci(
        event_name="workflow_dispatch",
        ref="refs/heads/main",
        sha=sha_a,
        changed_files=None,
        diff_note="dispatch",
        client=None,
        current_run_id=402,
        macos_only=True,
    )
    checks.append((
        "workflow_dispatch with macos_only runs macOS only",
        p_dispatch_mac.run_macos and not p_dispatch_mac.run_checks and not p_dispatch_mac.run_windows,
        str(p_dispatch_mac),
    ))

    # 13. Pre-release macOS tests: already passed in ci.yml -> skip; not passed -> run; API error -> run; dispatch -> skip.
    p_rel_skip = decide_release_macos(
        event_name="push",
        ref="refs/tags/v0.1.0",
        sha=sha_a,
        client=client_nightly_unchanged,
        current_run_id=501,
    )
    checks.append((
        "release tag skips macOS tests when exact commit already passed ci.yml macOS",
        not p_rel_skip.run_macos and p_rel_skip.reused_run_id == 301,
        str(p_rel_skip),
    ))

    p_rel_run = decide_release_macos(
        event_name="push",
        ref="refs/tags/v0.1.0",
        sha=sha_b,
        client=client_nightly_unchanged,
        current_run_id=502,
    )
    checks.append((
        "release tag runs macOS tests when commit has not passed hosted macOS",
        p_rel_run.run_macos,
        str(p_rel_run),
    ))

    p_rel_err = decide_release_macos(
        event_name="push",
        ref="refs/tags/v0.1.0",
        sha=sha_a,
        client=client_err,
        current_run_id=503,
    )
    checks.append((
        "release tag runs macOS tests on API error",
        p_rel_err.run_macos,
        str(p_rel_err),
    ))

    p_rel_dispatch = decide_release_macos(
        event_name="workflow_dispatch",
        ref="refs/heads/main",
        sha=sha_b,
        client=client_empty,
        current_run_id=504,
    )
    checks.append((
        "release workflow_dispatch skips hosted macOS test job",
        not p_rel_dispatch.run_macos,
        str(p_rel_dispatch),
    ))

    # 14. Real git diff test: stacked branch (code commit + docs commit on top) is NOT docs-only against main.
    import tempfile

    with tempfile.TemporaryDirectory() as tmp:
        def git(*args: str) -> str:
            res = subprocess.run(
                ["git", *args],
                cwd=tmp,
                check=True,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
            )
            return res.stdout.strip()

        git("init", "-b", "main")
        git("config", "user.name", "Test")
        git("config", "user.email", "test@example.com")
        git("config", "commit.gpgsign", "false")
        with open(os.path.join(tmp, "README.md"), "w", encoding="utf-8") as fh:
            fh.write("v1\n")
        git("add", "README.md")
        git("commit", "-m", "init")
        main_sha = git("rev-parse", "HEAD")
        git("update-ref", "refs/remotes/origin/main", main_sha)

        git("checkout", "-b", "feature")
        os.makedirs(os.path.join(tmp, "crates/attune-core/src"), exist_ok=True)
        with open(os.path.join(tmp, "crates/attune-core/src/lib.rs"), "w", encoding="utf-8") as fh:
            fh.write("// code\n")
        git("add", "crates/attune-core/src/lib.rs")
        git("commit", "-m", "code change")

        with open(os.path.join(tmp, "README.md"), "w", encoding="utf-8") as fh:
            fh.write("v2\n")
        git("add", "README.md")
        git("commit", "-m", "docs tweak on top")
        head_sha = git("rev-parse", "HEAD")

        files, note = changed_files_against_main(
            ref="refs/heads/feature",
            sha=head_sha,
            before=None,
            cwd=tmp,
        )
        checks.append((
            "branch with docs commit on top of code commit compares against main (not docs-only)",
            files is not None and "crates/attune-core/src/lib.rs" in files and not is_docs_only(files),
            f"files={files!r}, note={note}",
        ))

        # Pure docs branch on main IS docs-only.
        git("checkout", "-b", "docs-only", "main")
        with open(os.path.join(tmp, "AGENTS.md"), "w", encoding="utf-8") as fh:
            fh.write("guide\n")
        git("add", "AGENTS.md")
        git("commit", "-m", "docs only")
        docs_sha = git("rev-parse", "HEAD")
        files2, note2 = changed_files_against_main(
            ref="refs/heads/docs-only",
            sha=docs_sha,
            before=None,
            cwd=tmp,
        )
        checks.append((
            "docs-only branch against main is classified docs-only",
            files2 == ["AGENTS.md"] and is_docs_only(files2),
            f"files={files2!r}, note={note2}",
        ))

    failed = 0
    for label, ok, detail in checks:
        status = "PASS" if ok else "FAIL"
        print(f"{status}: {label} ({detail})")
        if not ok:
            failed += 1
    return 1 if failed else 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--mode", choices=("ci", "release-macos"), default="ci")
    parser.add_argument("--event", default=os.environ.get("GITHUB_EVENT_NAME", ""))
    parser.add_argument("--ref", default=os.environ.get("GITHUB_REF", ""))
    parser.add_argument("--sha", default=os.environ.get("GITHUB_SHA", ""))
    parser.add_argument("--before", default=os.environ.get("GITHUB_EVENT_BEFORE", ""))
    parser.add_argument("--repo", default=os.environ.get("GITHUB_REPOSITORY", ""))
    parser.add_argument("--run-id", default=os.environ.get("GITHUB_RUN_ID", ""))
    parser.add_argument("--base-ref", default="origin/main")
    parser.add_argument("--macos-only", action="store_true")
    parser.add_argument("--github-output", default=os.environ.get("GITHUB_OUTPUT", ""))
    parser.add_argument("--step-summary", default=os.environ.get("GITHUB_STEP_SUMMARY", ""))
    parser.add_argument("--self-test", action="store_true", help="run unit tests and exit")
    args = parser.parse_args()

    if args.self_test:
        return run_self_test()

    if not args.sha:
        print("GITHUB_SHA (or --sha) is required", file=sys.stderr)
        return 2

    current_run_id = int(args.run_id) if str(args.run_id).isdigit() else None
    token = os.environ.get("GITHUB_TOKEN", "")
    client = GitHubClient(args.repo, token) if args.repo else None

    if args.mode == "release-macos":
        plan = decide_release_macos(
            event_name=args.event,
            ref=args.ref,
            sha=args.sha,
            client=client,
            current_run_id=current_run_id,
        )
    else:
        changed_files: list[str] | None = None
        diff_note = args.event or "unknown"
        if args.event == "push":
            changed_files, diff_note = changed_files_against_main(
                ref=args.ref,
                sha=args.sha,
                before=args.before or None,
                base_ref=args.base_ref,
            )
        plan = decide_ci(
            event_name=args.event,
            ref=args.ref,
            sha=args.sha,
            changed_files=changed_files,
            diff_note=diff_note,
            client=client,
            current_run_id=current_run_id,
            macos_only=args.macos_only,
        )

    print(plan.reason)
    for k, v in plan.outputs().items():
        print(f"  {k}={v}")

    if args.github_output:
        write_github_output(args.github_output, plan.outputs())
    if args.step_summary:
        write_step_summary(args.step_summary, plan, mode=args.mode)

    return 0


if __name__ == "__main__":
    raise SystemExit(main())
