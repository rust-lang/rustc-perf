# Interpreting performance results

This guide explains how to read a rustc-perf comparison summary. For definitions
of benchmark names, profiles, scenarios, and other terms, see the
[glossary](./glossary.md).

## Start with the artifacts being compared

A comparison measures artifact B relative to artifact A. For a pull request, A is
usually the baseline and B is a compiler build containing the PR changes. The
relative change for each statistic is:

```text
100 * (B - A) / A
```

A positive value means that B uses more of the measured resource. For duration
or instruction counts, a positive value is generally a regression and a negative
value an improvement. Check the metric's unit before applying that interpretation
to other statistics.

## A percentage is not automatically significant

The comparison page can show many individual percentages. Small differences are
expected from measurement noise and normal variation between benchmarks.

A result is called **significant** when its change is an outlier compared with
historical data for that statistic. The significance threshold is therefore not
one universal percentage: it depends on the historical behavior of the metric and
test case. See [Comparison Analysis](./comparison-analysis.md) for the threshold
and classification details.

Even a significant result can have low **magnitude**. Magnitude considers both
the size of the percentage change and how far the result exceeds its significance
threshold. This prevents a small change in an unusually stable metric from being
treated the same as a large, actionable regression.

## Read the summary as a set of results

The overall label is based on the significant changes, their magnitudes, and the
balance between improvements and regressions:

- **Regression** means the relevant changes are predominantly regressions.
- **Improvement** means they are predominantly improvements.
- **Mixed** means both directions are present in amounts that prevent a single
  direction from describing the comparison.
- A comparison may contain individual significant results without being judged
  relevant enough to report as an overall change.

A single large benchmark can be informative, but it should not automatically
outweigh many consistent changes across the suite. Conversely, several related
regressions in one profile or scenario may point to a shared cause even when the
overall summary is mixed.

## Investigate outliers before drawing conclusions

When a result looks surprising:

1. Open the detailed comparison and identify the benchmark, profile, scenario,
   backend, target, and metric.
2. Compare the result with nearby points in its historical series. A one-off
   spike or drop may be measurement noise or collector interference.
3. Check whether similar changes appear in related test cases. For example, a
   pattern across `full` and incremental scenarios is more informative than an
   isolated result in one scenario.
4. Look at the absolute values and units as well as the percentage. A large
   relative change in a very short compilation may have little practical impact.
5. Remember that compile-time and runtime benchmarks measure different things.
   An improvement in one does not imply an improvement in the other.

If the result remains suspicious, rerun the comparison or ask the maintainers to
check the collector. Include the artifact SHAs, metric, test case, and a link to
the comparison when reporting it.

## What the summary does not tell you

The summary identifies where performance changed; it does not prove which code
change caused the difference. It also does not establish that the change matters
for every user workload. Use compiler profiles, benchmark-specific investigation,
and the PR's code changes to determine the cause and practical impact.
