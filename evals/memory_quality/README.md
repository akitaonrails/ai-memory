# Longitudinal provenance dev scorer

Score ranked, versioned evidence IDs per synthetic query snapshot. This is a
small development fixture and a scoring contract, **not** a native retrieval
run, a holdout, or an implementation of reflection. No judgments are inferred
from text similarity, no access permissions are enforced by this scorer, and
no records are read or written by the product.

```sh
python3 -B evals/memory_quality/longitudinal.py evals/memory_quality/example_predictions.json --k 3
python3 -B -m unittest discover -s evals/memory_quality -v
```

Supply a JSON object mapping every case ID to its ordered list of synthetic
evidence IDs. An empty ranking is valid; omitted cases and unknown IDs fail
instead of silently improving results. Order is significant. The example is
a hand-authored scorer positive control, not a candidate prediction.

Each case has a fixed view of the fictional Falcon/Quartz decision. At day
30 a lab run and a design review support it; the lab paraphrase adds no
independent root. By day 90 both have newer versions and an independent field
report disputes the conclusion. The reader cannot see the new design review.
By day 365 the later lab result moved out of scope and the first field report
was superseded. A sibling-project result is never in scope. This fixture
judges current evidence only; it does not model historical-answer queries.

Each pair is [found, eligible] under that viewer and snapshot. [0, 0] means
not applicable, not perfect recall. Duplicate IDs occupy rank positions but
do not improve root or conflict coverage. Out-of-scope IDs are counted across
the entire submitted ranking, even below the cutoff. Inspect cases separately;
stale results, conflicts, and scope errors are not one interchangeable score.
