#!/usr/bin/env python3
"""Checks the scorer on a fixture's own reference, as the bake-off did:
the reference scored as a system agrees 100 %; swapping two names changes
nothing; merging two speakers finds one voice fewer; shrinking every span to
its middle 40 % loses strict agreement but not assigned agreement.

    selftest.py <fixture dir>
"""
import os
import sys

sys.dont_write_bytecode = True
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import score  # noqa: E402


def main():
    folder = sys.argv[1]
    reference = score.load_reference(os.path.join(folder, "reference.tsv"))
    duration = max(end for _, _, end in reference) + 1
    names = sorted({who for who, _, _ in reference})
    spans = lambda rename=lambda who: who, shrink=0.0: [
        dict(speaker=rename(who), start=a + (b - a) * shrink, end=b - (b - a) * shrink) for who, a, b in reference]
    run = lambda system: score.score(reference, system, duration)

    exact = run(spans())
    assert abs(exact["agreement"] - 1) < 1e-9 and exact["der"] < 1e-9, exact
    swapped = run(spans(lambda who: {names[0]: names[1], names[1]: names[0]}.get(who, who)))
    assert abs(swapped["agreement"] - 1) < 1e-9, swapped
    merged = run(spans(lambda who: names[0] if who == names[1] else who))
    assert merged["voicesFound"] == len(names) - 1, merged
    middle = run(spans(shrink=0.3))
    assert middle["agreement"] < 0.9 and middle["assignedAgreement"] > 0.95, middle
    print(f"{folder}: scorer checks pass (shrunk: {middle['agreement']:.1%} strict, "
          f"{middle['assignedAgreement']:.1%} assigned)")


if __name__ == "__main__":
    main()
