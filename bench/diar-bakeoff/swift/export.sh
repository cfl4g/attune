#!/bin/bash
# Exports the Swift Attune (read only) into <out>, adds this harness as an
# extra file in its ConversationTracker module plus a `diar-bench` executable,
# and builds it in release. The Attune checkout itself is never written.
#
#   export.sh <Swift Attune checkout> <out dir>
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
ATTUNE="$1"; OUT="$2"
rm -rf "$OUT"; mkdir -p "$OUT"
git -C "$ATTUNE" archive HEAD | tar -x -C "$OUT"
git -C "$ATTUNE" rev-parse HEAD > "$OUT/ATTUNE_REVISION"
cp "$HERE/DiarBench.swift" "$OUT/Sources/ConversationTracker/"
mkdir -p "$OUT/Sources/DiarBench" && cp "$HERE/main.swift" "$OUT/Sources/DiarBench/"
python3 - "$OUT/Package.swift" <<'PY'
import sys
p = sys.argv[1]; s = open(p).read()
s = s.replace("    products: [", "    products: [\n        .executable(name: \"diar-bench\", targets: [\"DiarBench\"]),", 1)
s = s.replace("    targets: [", "    targets: [\n        .executableTarget(name: \"DiarBench\", dependencies: [\"ConversationTracker\"]),", 1)
open(p, "w").write(s)
PY
cd "$OUT" && swift build -c release --product diar-bench
