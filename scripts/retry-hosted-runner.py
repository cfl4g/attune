#!/usr/bin/env python3
"""Retry GitHub Actions runs that failed solely because no hosted runner was acquired.

GitHub cancels a queued hosted job after ~15 minutes with zero steps, no runner,
and the failure annotation:
    "The job was not acquired by Runner of type hosted even after multiple attempts"

Because reruns triggered via GITHUB_TOKEN do not fire workflow_run again, this
script is driven by a 15-minute schedule in .github/workflows/retry-hosted-runner.yml.
"""

from __future__ import annotations

import argparse
import dataclasses
import datetime as dt
import json
import os
import sys
import urllib.error
import urllib.parse
import urllib.request
from typing import Any

NOT_ACQUIRED_MESSAGE = (
    "The job was not acquired by Runner of type hosted even after multiple attempts"
)
CI_WORKFLOW_FILE = "ci.yml"
RELEASE_WORKFLOW_FILE = "release.yml"
MIN_COOLDOWN_MINUTES = 10
MAX_AGE_HOURS = 24
MAX_CI_ATTEMPTS = 8
MAX_RELEASE_ATTEMPTS = 24
RUNS_PER_PAGE = 50


@dataclasses.dataclass(frozen=True)
class Decision:
    should_retry: bool
    reason: str


def parse_timestamp(value: str) -> dt.datetime:
    if value.endswith("Z"):
        value = value[:-1] + "+00:00"
    parsed = dt.datetime.fromisoformat(value)
    if parsed.tzinfo is None:
        return parsed.replace(tzinfo=dt.timezone.utc)
    return parsed.astimezone(dt.timezone.utc)


def evaluate_run(
    run: dict[str, Any],
    jobs: list[dict[str, Any]],
    annotations_by_job: dict[int, list[dict[str, Any]]],
    *,
    main_head_sha: str | None,
    now: dt.datetime,
    min_cooldown_minutes: int = MIN_COOLDOWN_MINUTES,
    max_age_hours: int = MAX_AGE_HOURS,
    max_ci_attempts: int = MAX_CI_ATTEMPTS,
    max_release_attempts: int = MAX_RELEASE_ATTEMPTS,
) -> Decision:
    if run.get("status") != "completed":
        return Decision(False, f"status is {run.get('status')!r}, not completed")

    conclusion = run.get("conclusion")
    if conclusion != "failure":
        return Decision(False, f"conclusion is {conclusion!r}, not failure")

    name = run.get("name")
    event = run.get("event")
    head_branch = run.get("head_branch")
    head_sha = run.get("head_sha")
    attempt = int(run.get("run_attempt") or 1)

    if name == "CI":
        if event not in ("push", "schedule", "workflow_dispatch") or head_branch != "main":
            return Decision(
                False,
                f"CI run is event={event!r} branch={head_branch!r}, not push/schedule/workflow_dispatch on main",
            )
        if not main_head_sha or head_sha != main_head_sha:
            return Decision(
                False,
                f"main moved on (run {head_sha!r} != main {main_head_sha!r})",
            )
        if attempt >= max_ci_attempts:
            return Decision(
                False,
                f"CI attempt cap reached ({attempt} >= {max_ci_attempts})",
            )
    elif name == "Release":
        if event not in ("push", "workflow_dispatch"):
            return Decision(False, f"Release run event is {event!r}")
        if attempt >= max_release_attempts:
            return Decision(
                False,
                f"Release attempt cap reached ({attempt} >= {max_release_attempts})",
            )
    else:
        return Decision(False, f"workflow {name!r} is not managed")

    updated_raw = run.get("updated_at")
    if not updated_raw:
        return Decision(False, "missing updated_at timestamp")
    elapsed = now - parse_timestamp(updated_raw)
    if elapsed < dt.timedelta(minutes=min_cooldown_minutes):
        return Decision(
            False,
            f"cooldown active ({int(elapsed.total_seconds())}s < {min_cooldown_minutes * 60}s)",
        )
    if elapsed > dt.timedelta(hours=max_age_hours):
        return Decision(
            False,
            f"run older than {max_age_hours}h ({int(elapsed.total_seconds() // 3600)}h)",
        )

    unsuccessful = [
        job
        for job in jobs
        if job.get("conclusion") not in ("success", "skipped")
    ]
    if not unsuccessful:
        return Decision(False, "no unsuccessful jobs found")

    for job in unsuccessful:
        job_id = job.get("id")
        job_name = job.get("name")
        steps = job.get("steps") or []
        runner_id = job.get("runner_id")
        runner_name = job.get("runner_name") or ""
        if steps:
            return Decision(
                False,
                f"job {job_name!r} ({job_id}) ran {len(steps)} step(s)",
            )
        if runner_id or runner_name:
            return Decision(
                False,
                f"job {job_name!r} ({job_id}) acquired runner {runner_name!r} ({runner_id})",
            )
        annotations = annotations_by_job.get(int(job_id), []) if job_id is not None else []
        messages = [a.get("message", "") for a in annotations]
        if not any(NOT_ACQUIRED_MESSAGE in m for m in messages):
            return Decision(
                False,
                f"job {job_name!r} ({job_id}) lacks runner-not-acquired annotation ({messages!r})",
            )

    names = ", ".join(str(j.get("name")) for j in unsuccessful)
    return Decision(
        True,
        f"all {len(unsuccessful)} unsuccessful job(s) failed to acquire a hosted runner ({names}); attempt {attempt}",
    )


class GitHubClient:
    def __init__(self, repo: str, token: str) -> None:
        self.repo = repo
        self.token = token

    def request(self, method: str, path: str) -> Any:
        url = f"https://api.github.com{path}"
        req = urllib.request.Request(
            url,
            method=method,
            headers={
                "Accept": "application/vnd.github+json",
                "Authorization": f"Bearer {self.token}",
                "X-GitHub-Api-Version": "2022-11-28",
                "User-Agent": "attune-retry-hosted-runner",
            },
        )
        try:
            with urllib.request.urlopen(req, timeout=30) as resp:
                raw = resp.read()
                if not raw:
                    return None
                return json.loads(raw.decode("utf-8"))
        except urllib.error.HTTPError as err:
            body = err.read().decode("utf-8", errors="replace")
            raise RuntimeError(f"GitHub API {method} {path} failed ({err.code}): {body}") from err

    def main_head_sha(self) -> str:
        data = self.request("GET", f"/repos/{self.repo}/git/ref/heads/main")
        return str(data["object"]["sha"])

    def list_workflow_runs(
        self,
        workflow_file: str,
        per_page: int = RUNS_PER_PAGE,
    ) -> list[dict[str, Any]]:
        # Omit status=completed: GitHub's filtered workflow-runs endpoint can drop
        # re-run runs even when their status is completed; evaluate_run filters status.
        query = urllib.parse.urlencode({"per_page": per_page})
        data = self.request(
            "GET",
            f"/repos/{self.repo}/actions/workflows/{workflow_file}/runs?{query}",
        )
        return list(data.get("workflow_runs") or [])

    def get_run(self, run_id: int) -> dict[str, Any]:
        return dict(self.request("GET", f"/repos/{self.repo}/actions/runs/{run_id}"))

    def list_attempt_jobs(self, run_id: int, attempt: int) -> list[dict[str, Any]]:
        data = self.request(
            "GET",
            f"/repos/{self.repo}/actions/runs/{run_id}/attempts/{attempt}/jobs?per_page=100",
        )
        return list(data.get("jobs") or [])

    def list_job_annotations(self, job_id: int) -> list[dict[str, Any]]:
        data = self.request("GET", f"/repos/{self.repo}/check-runs/{job_id}/annotations")
        return list(data or [])

    def rerun_failed_jobs(self, run_id: int) -> None:
        self.request("POST", f"/repos/{self.repo}/actions/runs/{run_id}/rerun-failed-jobs")


def inspect_and_decide(
    client: GitHubClient,
    run: dict[str, Any],
    *,
    main_head_sha: str,
    now: dt.datetime,
) -> Decision:
    # Fast pre-check before fetching jobs/annotations for clearly ineligible runs.
    if run.get("status") != "completed" or run.get("conclusion") != "failure":
        return evaluate_run(run, [], {}, main_head_sha=main_head_sha, now=now)

    run_id = int(run["id"])
    attempt = int(run.get("run_attempt") or 1)
    jobs = client.list_attempt_jobs(run_id, attempt)
    annotations_by_job: dict[int, list[dict[str, Any]]] = {}
    for job in jobs:
        if job.get("conclusion") not in ("success", "skipped") and not job.get("steps"):
            jid = int(job["id"])
            annotations_by_job[jid] = client.list_job_annotations(jid)
    return evaluate_run(
        run,
        jobs,
        annotations_by_job,
        main_head_sha=main_head_sha,
        now=now,
    )


def confirm_retryable(
    client: GitHubClient,
    run: dict[str, Any],
    *,
    now: dt.datetime,
    min_cooldown_minutes: int = MIN_COOLDOWN_MINUTES,
) -> Decision:
    run_id = int(run["id"])
    expected_attempt = int(run.get("run_attempt") or 1)
    fresh = client.get_run(run_id)
    fresh_status = fresh.get("status")
    if fresh_status != "completed":
        return Decision(
            False,
            f"recheck before rerun: status changed to {fresh_status!r}",
        )
    fresh_conclusion = fresh.get("conclusion")
    if fresh_conclusion != "failure":
        return Decision(
            False,
            f"recheck before rerun: conclusion changed to {fresh_conclusion!r}",
        )
    fresh_attempt = int(fresh.get("run_attempt") or 1)
    if fresh_attempt != expected_attempt:
        return Decision(
            False,
            f"recheck before rerun: run_attempt changed ({expected_attempt} -> {fresh_attempt})",
        )
    fresh_updated = fresh.get("updated_at")
    if fresh_updated and fresh_updated != run.get("updated_at"):
        elapsed = now - parse_timestamp(fresh_updated)
        if elapsed < dt.timedelta(minutes=min_cooldown_minutes):
            return Decision(
                False,
                f"recheck before rerun: cooldown active ({int(elapsed.total_seconds())}s < {min_cooldown_minutes * 60}s)",
            )
    return Decision(True, f"confirmed completed failure at attempt {fresh_attempt}")


def process_runs(
    client: GitHubClient,
    *,
    main_head_sha: str,
    now: dt.datetime,
    dry_run: bool = False,
    per_page: int = RUNS_PER_PAGE,
) -> tuple[int, int]:
    candidates: list[dict[str, Any]] = []
    for wf in (CI_WORKFLOW_FILE, RELEASE_WORKFLOW_FILE):
        candidates.extend(client.list_workflow_runs(wf, per_page=per_page))

    retried = 0
    for run in candidates:
        run_id = int(run["id"])
        decision = inspect_and_decide(client, run, main_head_sha=main_head_sha, now=now)
        if decision.should_retry:
            recheck = confirm_retryable(client, run, now=now)
            if not recheck.should_retry:
                decision = recheck
        action = "RETRY" if decision.should_retry else "SKIP"
        print(
            f"run {run_id} ({run.get('name')} {run.get('head_branch')} "
            f"attempt {run.get('run_attempt')}): {action} — {decision.reason}"
        )
        if decision.should_retry and not dry_run:
            client.rerun_failed_jobs(run_id)
            retried += 1
            print(f"Triggered rerun-failed-jobs for run {run_id}")

    return len(candidates), retried


def run_self_test() -> int:
    now = dt.datetime(2026, 12, 21, 22, 30, 0, tzinfo=dt.timezone.utc)
    main_sha = "2365032e5a0ac83d42078d78f404ffece3744ada"
    recent = "2026-12-21T22:10:25Z"

    def make_run(**overrides: Any) -> dict[str, Any]:
        base = {
            "id": 100,
            "name": "CI",
            "event": "push",
            "head_branch": "main",
            "head_sha": main_sha,
            "status": "completed",
            "conclusion": "failure",
            "run_attempt": 1,
            "updated_at": recent,
        }
        base.update(overrides)
        return base

    unacquired_job = {
        "id": 1,
        "name": "macOS",
        "conclusion": "cancelled",
        "runner_id": 0,
        "runner_name": "",
        "steps": [],
    }
    passed_job = {
        "id": 2,
        "name": "Windows",
        "conclusion": "success",
        "runner_id": 42,
        "runner_name": "GitHub Actions 42",
        "steps": [{"name": "Run"}],
    }
    skipped_publish = {
        "id": 3,
        "name": "publish",
        "conclusion": "skipped",
        "runner_id": None,
        "runner_name": None,
        "steps": [],
    }
    not_acquired_ann = {1: [{"annotation_level": "failure", "message": NOT_ACQUIRED_MESSAGE}]}

    cases = [
        (
            "eligible CI on main",
            evaluate_run(make_run(), [passed_job, unacquired_job], not_acquired_ann, main_head_sha=main_sha, now=now),
            True,
        ),
        (
            "eligible CI nightly schedule on main",
            evaluate_run(
                make_run(event="schedule"),
                [unacquired_job],
                not_acquired_ann,
                main_head_sha=main_sha,
                now=now,
            ),
            True,
        ),
        (
            "eligible CI workflow_dispatch on main",
            evaluate_run(
                make_run(event="workflow_dispatch"),
                [passed_job, unacquired_job],
                not_acquired_ann,
                main_head_sha=main_sha,
                now=now,
            ),
            True,
        ),
        (
            "CI schedule rejected when main moved on",
            evaluate_run(
                make_run(event="schedule", head_sha="oldsha"),
                [unacquired_job],
                not_acquired_ann,
                main_head_sha=main_sha,
                now=now,
            ),
            False,
        ),
        (
            "CI workflow_dispatch on non-main branch rejected",
            evaluate_run(
                make_run(event="workflow_dispatch", head_branch="mlh/feature"),
                [passed_job, unacquired_job],
                not_acquired_ann,
                main_head_sha=main_sha,
                now=now,
            ),
            False,
        ),
        (
            "eligible Release tag with skipped publish",
            evaluate_run(
                make_run(name="Release", head_branch="v0.0.9", run_attempt=10),
                [passed_job, unacquired_job, skipped_publish],
                not_acquired_ann,
                main_head_sha=main_sha,
                now=now,
            ),
            True,
        ),
        (
            "eligible Release workflow_dispatch",
            evaluate_run(
                make_run(name="Release", event="workflow_dispatch", head_branch="main", run_attempt=2),
                [passed_job, unacquired_job, skipped_publish],
                not_acquired_ann,
                main_head_sha=main_sha,
                now=now,
            ),
            True,
        ),
        (
            "human-cancelled run rejected",
            evaluate_run(
                make_run(conclusion="cancelled"),
                [passed_job, unacquired_job],
                {1: [{"annotation_level": "failure", "message": "The run was canceled by @cfl4g."}]},
                main_head_sha=main_sha,
                now=now,
            ),
            False,
        ),
        (
            "main moved on rejected",
            evaluate_run(
                make_run(head_sha="oldsha"),
                [passed_job, unacquired_job],
                not_acquired_ann,
                main_head_sha=main_sha,
                now=now,
            ),
            False,
        ),
        (
            "non-main CI branch rejected",
            evaluate_run(
                make_run(head_branch="mlh/feature"),
                [passed_job, unacquired_job],
                not_acquired_ann,
                main_head_sha=main_sha,
                now=now,
            ),
            False,
        ),
        (
            "cooldown not elapsed rejected",
            evaluate_run(
                make_run(updated_at="2026-12-21T22:25:00Z"),
                [passed_job, unacquired_job],
                not_acquired_ann,
                main_head_sha=main_sha,
                now=now,
            ),
            False,
        ),
        (
            "CI attempt cap reached rejected",
            evaluate_run(
                make_run(run_attempt=MAX_CI_ATTEMPTS),
                [passed_job, unacquired_job],
                not_acquired_ann,
                main_head_sha=main_sha,
                now=now,
            ),
            False,
        ),
        (
            "Release attempt cap reached rejected",
            evaluate_run(
                make_run(name="Release", head_branch="v0.0.9", run_attempt=MAX_RELEASE_ATTEMPTS),
                [passed_job, unacquired_job],
                not_acquired_ann,
                main_head_sha=main_sha,
                now=now,
            ),
            False,
        ),
        (
            "real job failure with steps rejected",
            evaluate_run(
                make_run(),
                [
                    unacquired_job,
                    {
                        "id": 4,
                        "name": "Linux",
                        "conclusion": "failure",
                        "runner_id": 99,
                        "runner_name": "GitHub Actions 99",
                        "steps": [{"name": "Test"}],
                    },
                ],
                not_acquired_ann,
                main_head_sha=main_sha,
                now=now,
            ),
            False,
        ),
        (
            "missing annotation rejected",
            evaluate_run(
                make_run(),
                [passed_job, unacquired_job],
                {1: [{"annotation_level": "notice", "message": "Due to capacity constraints"}]},
                main_head_sha=main_sha,
                now=now,
            ),
            False,
        ),
        (
            "stale run >24h rejected",
            evaluate_run(
                make_run(updated_at="2026-12-20T21:00:00Z"),
                [passed_job, unacquired_job],
                not_acquired_ann,
                main_head_sha=main_sha,
                now=now,
            ),
            False,
        ),
    ]

    failed = 0
    for label, decision, expected in cases:
        ok = decision.should_retry is expected
        status = "PASS" if ok else "FAIL"
        print(f"{status}: {label} -> should_retry={decision.should_retry} ({decision.reason})")
        if not ok:
            failed += 1

    # End-to-end listing + recheck tests against a fake GitHub API client.
    rerun_only_unfiltered = make_run(
        id=51063909303,
        name="Release",
        event="workflow_dispatch",
        head_branch="main",
        run_attempt=5,
    )
    in_progress_run = make_run(
        id=51063909304,
        name="Release",
        event="workflow_dispatch",
        head_branch="main",
        status="in_progress",
        conclusion=None,
        run_attempt=1,
    )
    stale_list_run = make_run(
        id=51063909305,
        name="CI",
        event="push",
        head_branch="main",
        run_attempt=2,
    )

    class FakeGitHubClient(GitHubClient):
        def __init__(
            self,
            *,
            ci_runs: list[dict[str, Any]],
            release_runs: list[dict[str, Any]],
            live_runs: dict[int, dict[str, Any]],
        ) -> None:
            super().__init__("example/repo", "fake-token")
            self.ci_runs = ci_runs
            self.release_runs = release_runs
            self.live_runs = live_runs
            self.rerun_ids: list[int] = []
            self.list_queries: list[dict[str, list[str]]] = []
            self.jobs_fetched_for: list[int] = []

        def request(self, method: str, path: str) -> Any:
            parsed = urllib.parse.urlsplit(path)
            qs = urllib.parse.parse_qs(parsed.query)
            if method == "GET" and parsed.path.endswith(f"/actions/workflows/{CI_WORKFLOW_FILE}/runs"):
                self.list_queries.append(qs)
                runs = self.ci_runs
                if "status" in qs:
                    runs = [r for r in runs if r.get("status") in qs["status"] and int(r.get("run_attempt") or 1) == 1]
                return {"workflow_runs": runs}
            if method == "GET" and parsed.path.endswith(f"/actions/workflows/{RELEASE_WORKFLOW_FILE}/runs"):
                self.list_queries.append(qs)
                runs = self.release_runs
                # Simulate GitHub omitting re-run runs when status=completed is passed.
                if "status" in qs:
                    runs = [r for r in runs if r.get("status") in qs["status"] and int(r.get("run_attempt") or 1) == 1]
                return {"workflow_runs": runs}
            if method == "GET" and "/actions/runs/" in parsed.path and parsed.path.endswith("/jobs"):
                run_id = int(parsed.path.split("/actions/runs/")[1].split("/")[0])
                self.jobs_fetched_for.append(run_id)
                return {"jobs": [passed_job, unacquired_job]}
            if method == "GET" and "/actions/runs/" in parsed.path:
                run_id = int(parsed.path.rsplit("/", 1)[1])
                return self.live_runs[run_id]
            if method == "GET" and "/check-runs/" in parsed.path and parsed.path.endswith("/annotations"):
                return not_acquired_ann[1]
            if method == "POST" and parsed.path.endswith("/rerun-failed-jobs"):
                run_id = int(parsed.path.split("/actions/runs/")[1].split("/")[0])
                self.rerun_ids.append(run_id)
                return None
            raise AssertionError(f"unexpected request: {method} {path}")

    fake = FakeGitHubClient(
        ci_runs=[stale_list_run],
        release_runs=[rerun_only_unfiltered, in_progress_run],
        live_runs={
            rerun_only_unfiltered["id"]: dict(rerun_only_unfiltered),
            in_progress_run["id"]: dict(in_progress_run),
            stale_list_run["id"]: {
                **stale_list_run,
                "status": "in_progress",
                "conclusion": None,
                "run_attempt": 3,
            },
        },
    )
    inspected, retried = process_runs(fake, main_head_sha=main_sha, now=now, dry_run=False)
    e2e_checks = [
        (
            "list requests omit status filter",
            all("status" not in q for q in fake.list_queries) and len(fake.list_queries) == 2,
            f"queries={fake.list_queries!r}",
        ),
        (
            "unfiltered completed failed re-run is retried",
            fake.rerun_ids == [rerun_only_unfiltered["id"]] and retried == 1,
            f"rerun_ids={fake.rerun_ids!r}, retried={retried}",
        ),
        (
            "in_progress run is skipped without fetching jobs",
            in_progress_run["id"] not in fake.jobs_fetched_for and in_progress_run["id"] not in fake.rerun_ids,
            f"jobs_fetched_for={fake.jobs_fetched_for!r}, rerun_ids={fake.rerun_ids!r}",
        ),
        (
            "stale listed run already in_progress on recheck is not double-retried",
            stale_list_run["id"] not in fake.rerun_ids and inspected == 3,
            f"rerun_ids={fake.rerun_ids!r}, inspected={inspected}",
        ),
    ]
    for label, ok, detail in e2e_checks:
        status = "PASS" if ok else "FAIL"
        print(f"{status}: {label} ({detail})")
        if not ok:
            failed += 1

    return 1 if failed else 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo", default=os.environ.get("GITHUB_REPOSITORY", ""))
    parser.add_argument("--dry-run", action="store_true", help="evaluate without triggering reruns")
    parser.add_argument("--check-run", type=int, action="append", help="evaluate specific run ID(s)")
    parser.add_argument("--self-test", action="store_true", help="run unit tests and exit")
    args = parser.parse_args()

    if args.self_test:
        return run_self_test()

    token = os.environ.get("GITHUB_TOKEN", "")
    if not token:
        print("GITHUB_TOKEN is required", file=sys.stderr)
        return 2
    if not args.repo:
        print("GITHUB_REPOSITORY (or --repo) is required", file=sys.stderr)
        return 2

    client = GitHubClient(args.repo, token)
    main_sha = client.main_head_sha()
    now = dt.datetime.now(dt.timezone.utc)

    if args.check_run:
        for run_id in args.check_run:
            run = client.get_run(run_id)
            decision = inspect_and_decide(client, run, main_head_sha=main_sha, now=now)
            action = "RETRY" if decision.should_retry else "SKIP"
            print(f"run {run_id} ({run.get('name')} attempt {run.get('run_attempt')}): {action} — {decision.reason}")
        return 0

    inspected, retried = process_runs(
        client,
        main_head_sha=main_sha,
        now=now,
        dry_run=args.dry_run,
    )
    print(f"Done: inspected {inspected} run(s), retried {retried} (dry_run={args.dry_run})")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
