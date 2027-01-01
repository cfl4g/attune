#!/usr/bin/env python3
"""Check prior GitHub Actions results for nightly macOS and release gating.

Two modes:
- --mode nightly-macos (used by ci.yml on schedule):
    Decides whether the hosted macOS job should run on main. Skips only when
    this exact commit already passed the hosted macOS job in ci.yml; runs on
    new commits, prior failures, or any GitHub API lookup error.
- --mode release-gate (used by release.yml):
    On a v* tag push, verifies that this exact commit already passed all four
    required Linux and Windows jobs in ci.yml (exiting non-zero if any failed,
    was skipped, is missing, or the API lookup fails), and decides whether
    release.yml must run its hosted macOS tests job (skipping only if this
    exact commit already passed hosted macOS tests in ci.yml or release.yml).
    On workflow_dispatch (artifact build only, never publishing), exits 0 with
    run_macos=false.
"""

from __future__ import annotations

import argparse
import dataclasses
import json
import os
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

RUNS_PER_PAGE = 100


@dataclasses.dataclass(frozen=True)
class GateResult:
    ok: bool
    run_macos: bool
    reason: str
    linux_windows_run_url: str | None = None
    macos_run_url: str | None = None

    def outputs(self) -> dict[str, str]:
        return {
            "run_macos": "true" if self.run_macos else "false",
            "reason": self.reason,
        }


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


def decide_nightly_macos(
    *,
    sha: str,
    client: GitHubClient | None,
    current_run_id: int | None,
) -> GateResult:
    if client is None:
        return GateResult(
            ok=True,
            run_macos=True,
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
        return GateResult(
            ok=True,
            run_macos=True,
            reason=f"Nightly schedule: lookup failed ({err}); running hosted macOS job conservatively.",
        )
    if passing is not None:
        rid = int(passing["id"])
        url = str(passing.get("html_url") or "") or None
        return GateResult(
            ok=True,
            run_macos=False,
            reason=f"Nightly schedule: main ({sha[:12]}) unchanged since passing hosted macOS run #{rid}; skipping.",
            macos_run_url=url,
        )
    return GateResult(
        ok=True,
        run_macos=True,
        reason=f"Nightly schedule: main ({sha[:12]}) has no passing hosted macOS run yet; running macOS job.",
    )


def decide_release_gate(
    *,
    event_name: str,
    ref: str,
    sha: str,
    client: GitHubClient | None,
    current_run_id: int | None,
) -> GateResult:
    if event_name != "push" or not ref.startswith("refs/tags/v"):
        return GateResult(
            ok=True,
            run_macos=False,
            reason="On-demand Release dispatch (not publishing a v* tag): skipping release CI gate and hosted macOS tests.",
        )

    if client is None:
        return GateResult(
            ok=False,
            run_macos=False,
            reason=f"Release tag {ref}: cannot verify Linux and Windows CI results without GitHub API access; refusing to publish.",
        )

    try:
        lw_run = find_passing_run(
            client,
            workflow_file=CI_WORKFLOW_FILE,
            head_sha=sha,
            required_jobs=LINUX_WINDOWS_JOBS,
            current_run_id=current_run_id,
        )
    except Exception as err:  # noqa: BLE001 — never publish when verification fails
        return GateResult(
            ok=False,
            run_macos=False,
            reason=f"Release tag {ref}: failed to verify Linux and Windows CI results for {sha[:12]} ({err}); refusing to publish.",
        )

    if lw_run is None:
        required_list = ", ".join(LINUX_WINDOWS_JOBS)
        return GateResult(
            ok=False,
            run_macos=False,
            reason=(
                f"Release commit {sha[:12]} has not passed all required Linux and Windows CI jobs "
                f"({required_list}) in ci.yml. Wait for main CI to pass or fix any failure before releasing."
            ),
        )

    lw_id = int(lw_run["id"])
    lw_url = str(lw_run.get("html_url") or "") or None

    try:
        mac_run = find_passing_run(
            client,
            workflow_file=CI_WORKFLOW_FILE,
            head_sha=sha,
            required_jobs=(MACOS_JOB,),
            current_run_id=current_run_id,
            prefer_oldest_schedule=True,
        )
        if mac_run is None:
            mac_run = find_passing_run(
                client,
                workflow_file=RELEASE_WORKFLOW_FILE,
                head_sha=sha,
                required_jobs=(RELEASE_MACOS_TEST_JOB,),
                current_run_id=current_run_id,
            )
    except Exception as err:  # noqa: BLE001 — never skip release macOS tests on API error
        return GateResult(
            ok=True,
            run_macos=True,
            reason=(
                f"Release commit {sha[:12]} passed Linux and Windows in CI run #{lw_id}; "
                f"hosted macOS lookup failed ({err}), so running macOS tests before publish."
            ),
            linux_windows_run_url=lw_url,
        )

    if mac_run is not None:
        mac_id = int(mac_run["id"])
        mac_url = str(mac_run.get("html_url") or "") or None
        return GateResult(
            ok=True,
            run_macos=False,
            reason=(
                f"Release commit {sha[:12]} already passed Linux and Windows (run #{lw_id}) "
                f"and hosted macOS tests (run #{mac_id}); skipping duplicate macOS tests."
            ),
            linux_windows_run_url=lw_url,
            macos_run_url=mac_url,
        )

    return GateResult(
        ok=True,
        run_macos=True,
        reason=(
            f"Release commit {sha[:12]} passed Linux and Windows in CI run #{lw_id}; "
            f"running hosted macOS tests before publish."
        ),
        linux_windows_run_url=lw_url,
    )


def write_github_output(path: str, values: dict[str, str]) -> None:
    with open(path, "a", encoding="utf-8") as fh:
        for key, value in values.items():
            clean = value.replace("\r", " ").replace("\n", " ")
            fh.write(f"{key}={clean}\n")


def write_step_summary(path: str, result: GateResult, *, mode: str) -> None:
    title = "Release CI gate" if mode == "release-gate" else "Nightly macOS selection"
    lines = [f"### {title}", "", result.reason, ""]
    if result.linux_windows_run_url:
        lines.append(f"- Verified Linux and Windows CI run: {result.linux_windows_run_url}")
    if result.macos_run_url:
        lines.append(f"- Verified hosted macOS run: {result.macos_run_url}")
    if result.linux_windows_run_url or result.macos_run_url:
        lines.append("")
    lines.append(f"Gate passed: `{'true' if result.ok else 'false'}` | Run hosted macOS job: `{'true' if result.run_macos else 'false'}`")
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
            fail_on_call: int | None = None,
        ) -> None:
            super().__init__("example/repo", "fake-token")
            self.runs_by_wf = runs_by_wf or {}
            self.jobs_by_run = jobs_by_run or {}
            self.fail_with = fail_with
            self.fail_on_call = fail_on_call
            self.call_count = 0
            self.job_fetches: list[int] = []

        def list_workflow_runs_for_sha(
            self,
            workflow_file: str,
            head_sha: str,
            per_page: int = RUNS_PER_PAGE,
        ) -> list[dict[str, Any]]:
            self.call_count += 1
            if self.fail_with is not None and (self.fail_on_call is None or self.call_count >= self.fail_on_call):
                raise self.fail_with
            return [
                r
                for r in self.runs_by_wf.get(workflow_file, [])
                if r.get("head_sha") == head_sha
            ]

        def list_run_jobs(self, run_id: int) -> list[dict[str, Any]]:
            if self.fail_with is not None and self.fail_on_call is None:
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

    lw_jobs = [make_job(name) for name in LINUX_WINDOWS_JOBS]
    lw_plus_skipped_mac = [*lw_jobs, make_job(MACOS_JOB, "skipped")]
    quick_only_jobs = [
        make_job(QUICK_CHECK_JOB),
        make_job(LINUX_GPU_JOB, "skipped"),
        make_job(LINUX_MODEL_JOB, "skipped"),
        make_job(WINDOWS_JOB, "skipped"),
    ]

    checks: list[tuple[str, bool, str]] = []

    # 1. Nightly macOS: main unchanged since last passing nightly run (oldest-first).
    client_nightly = FakeGitHubClient(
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
    r_nightly_skip = decide_nightly_macos(sha=sha_a, client=client_nightly, current_run_id=304)
    checks.append((
        "nightly skips when main unchanged since last passing nightly Mac run (checks oldest first)",
        r_nightly_skip.ok and not r_nightly_skip.run_macos and client_nightly.job_fetches == [301],
        f"{r_nightly_skip}, fetches={client_nightly.job_fetches}",
    ))

    # 2. Nightly macOS: main changed -> runs macOS.
    r_nightly_changed = decide_nightly_macos(sha=sha_b, client=client_nightly, current_run_id=305)
    checks.append((
        "nightly runs macOS when main changed",
        r_nightly_changed.ok and r_nightly_changed.run_macos,
        str(r_nightly_changed),
    ))

    # 3. Nightly macOS: prior nightly failed -> runs macOS.
    client_nightly_fail = FakeGitHubClient(
        runs_by_wf={CI_WORKFLOW_FILE: [make_run(310, head_sha=sha_a, event="schedule", conclusion="failure")]},
        jobs_by_run={310: [make_job(MACOS_JOB, "failure")]},
    )
    r_nightly_retry = decide_nightly_macos(sha=sha_a, client=client_nightly_fail, current_run_id=311)
    checks.append((
        "nightly runs macOS when prior nightly failed",
        r_nightly_retry.ok and r_nightly_retry.run_macos,
        str(r_nightly_retry),
    ))

    # 4. Nightly macOS: API error -> never skip!
    client_err = FakeGitHubClient(fail_with=RuntimeError("503 Service Unavailable"))
    r_nightly_err = decide_nightly_macos(sha=sha_a, client=client_err, current_run_id=312)
    checks.append((
        "nightly runs macOS on API lookup error",
        r_nightly_err.ok and r_nightly_err.run_macos,
        str(r_nightly_err),
    ))

    # 5. Release gate: Linux + Windows AND hosted macOS already passed -> ok, skip duplicate macOS.
    client_all_passed = FakeGitHubClient(
        runs_by_wf={
            CI_WORKFLOW_FILE: [
                make_run(402, head_sha=sha_a, event="schedule"),
                make_run(401, head_sha=sha_a, event="push"),
            ]
        },
        jobs_by_run={
            402: [make_job(MACOS_JOB, "success")],
            401: lw_plus_skipped_mac,
        },
    )
    r_rel_all = decide_release_gate(
        event_name="push",
        ref="refs/tags/v0.2.0",
        sha=sha_a,
        client=client_all_passed,
        current_run_id=500,
    )
    checks.append((
        "release gate passes and skips macos-tests when Linux, Windows, and macOS all passed",
        r_rel_all.ok and not r_rel_all.run_macos and r_rel_all.linux_windows_run_url is not None and r_rel_all.macos_run_url is not None,
        str(r_rel_all),
    ))

    # 6. Release gate: Linux + Windows passed, macOS not yet passed -> ok, run macos-tests.
    client_lw_only = FakeGitHubClient(
        runs_by_wf={CI_WORKFLOW_FILE: [make_run(401, head_sha=sha_a, event="push")]},
        jobs_by_run={401: lw_plus_skipped_mac},
    )
    r_rel_need_mac = decide_release_gate(
        event_name="push",
        ref="refs/tags/v0.2.0",
        sha=sha_a,
        client=client_lw_only,
        current_run_id=501,
    )
    checks.append((
        "release gate passes and runs macos-tests when Linux + Windows passed but macOS has not",
        r_rel_need_mac.ok and r_rel_need_mac.run_macos,
        str(r_rel_need_mac),
    ))

    # 7. Release gate: Linux + Windows passed in ci.yml and macOS tests passed in prior release.yml -> skip macos-tests.
    client_prior_rel_mac = FakeGitHubClient(
        runs_by_wf={
            CI_WORKFLOW_FILE: [make_run(401, head_sha=sha_a, event="push")],
            RELEASE_WORKFLOW_FILE: [make_run(450, head_sha=sha_a, event="push")],
        },
        jobs_by_run={
            401: lw_plus_skipped_mac,
            450: [make_job(RELEASE_MACOS_TEST_JOB, "success")],
        },
    )
    r_rel_prior_mac = decide_release_gate(
        event_name="push",
        ref="refs/tags/v0.2.0",
        sha=sha_a,
        client=client_prior_rel_mac,
        current_run_id=502,
    )
    checks.append((
        "release gate reuses passing macOS tests from a prior Release run on the same commit",
        r_rel_prior_mac.ok and not r_rel_prior_mac.run_macos,
        str(r_rel_prior_mac),
    ))

    # 8. Release gate: branch run only passed Quick checks (heavy jobs skipped) -> REFUSE!
    client_quick_only = FakeGitHubClient(
        runs_by_wf={CI_WORKFLOW_FILE: [make_run(410, head_sha=sha_a, event="push")]},
        jobs_by_run={410: quick_only_jobs},
    )
    r_rel_skipped = decide_release_gate(
        event_name="push",
        ref="refs/tags/v0.2.0",
        sha=sha_a,
        client=client_quick_only,
        current_run_id=503,
    )
    checks.append((
        "release gate refuses when Linux GPU/models/Windows were only skipped",
        not r_rel_skipped.ok and not r_rel_skipped.run_macos,
        str(r_rel_skipped),
    ))

    # 9. Release gate: Windows failed -> REFUSE!
    client_win_fail = FakeGitHubClient(
        runs_by_wf={CI_WORKFLOW_FILE: [make_run(411, head_sha=sha_a, event="push", conclusion="failure")]},
        jobs_by_run={
            411: [
                make_job(QUICK_CHECK_JOB),
                make_job(LINUX_GPU_JOB),
                make_job(LINUX_MODEL_JOB),
                make_job(WINDOWS_JOB, "failure"),
            ]
        },
    )
    r_rel_fail = decide_release_gate(
        event_name="push",
        ref="refs/tags/v0.2.0",
        sha=sha_a,
        client=client_win_fail,
        current_run_id=504,
    )
    checks.append((
        "release gate refuses when a required job failed",
        not r_rel_fail.ok,
        str(r_rel_fail),
    ))

    # 10. Release gate: no CI runs at all -> REFUSE!
    client_empty = FakeGitHubClient()
    r_rel_none = decide_release_gate(
        event_name="push",
        ref="refs/tags/v0.2.0",
        sha=sha_a,
        client=client_empty,
        current_run_id=505,
    )
    checks.append((
        "release gate refuses when commit has no CI runs",
        not r_rel_none.ok,
        str(r_rel_none),
    ))

    # 11. Release gate: API error during Linux+Windows check -> REFUSE!
    r_rel_err = decide_release_gate(
        event_name="push",
        ref="refs/tags/v0.2.0",
        sha=sha_a,
        client=client_err,
        current_run_id=506,
    )
    checks.append((
        "release gate refuses on GitHub API lookup error",
        not r_rel_err.ok,
        str(r_rel_err),
    ))

    # 12. Release gate: Linux+Windows verified, macOS lookup errors -> ok, run macos-tests conservatively!
    client_mac_err = FakeGitHubClient(
        runs_by_wf={CI_WORKFLOW_FILE: [make_run(401, head_sha=sha_a, event="push")]},
        jobs_by_run={401: lw_plus_skipped_mac},
        fail_with=RuntimeError("502 Bad Gateway"),
        fail_on_call=2,
    )
    r_rel_mac_err = decide_release_gate(
        event_name="push",
        ref="refs/tags/v0.2.0",
        sha=sha_a,
        client=client_mac_err,
        current_run_id=507,
    )
    checks.append((
        "release gate runs macos-tests when Linux+Windows passed but macOS lookup errored",
        r_rel_mac_err.ok and r_rel_mac_err.run_macos,
        str(r_rel_mac_err),
    ))

    # 13. Release workflow_dispatch (never publishes) -> ok, skip macos-tests.
    r_rel_dispatch = decide_release_gate(
        event_name="workflow_dispatch",
        ref="refs/heads/main",
        sha=sha_b,
        client=client_empty,
        current_run_id=508,
    )
    checks.append((
        "release workflow_dispatch skips gate and macos-tests",
        r_rel_dispatch.ok and not r_rel_dispatch.run_macos,
        str(r_rel_dispatch),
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
    parser.add_argument("--mode", choices=("nightly-macos", "release-gate"), required=False, default="nightly-macos")
    parser.add_argument("--event", default=os.environ.get("GITHUB_EVENT_NAME", ""))
    parser.add_argument("--ref", default=os.environ.get("GITHUB_REF", ""))
    parser.add_argument("--sha", default=os.environ.get("GITHUB_SHA", ""))
    parser.add_argument("--repo", default=os.environ.get("GITHUB_REPOSITORY", ""))
    parser.add_argument("--run-id", default=os.environ.get("GITHUB_RUN_ID", ""))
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

    if args.mode == "release-gate":
        result = decide_release_gate(
            event_name=args.event,
            ref=args.ref,
            sha=args.sha,
            client=client,
            current_run_id=current_run_id,
        )
    else:
        result = decide_nightly_macos(
            sha=args.sha,
            client=client,
            current_run_id=current_run_id,
        )

    if result.ok:
        print(result.reason)
    else:
        print(f"::error::{result.reason}", file=sys.stderr)

    for k, v in result.outputs().items():
        print(f"  {k}={v}")

    if args.github_output:
        write_github_output(args.github_output, result.outputs())
    if args.step_summary:
        write_step_summary(args.step_summary, result, mode=args.mode)

    return 0 if result.ok else 1


if __name__ == "__main__":
    raise SystemExit(main())
