Series: full, 100 runs per cell, 600 browser sessions. Each signal: runs identical to run 0 / size of the largest group / number of distinct outcomes (a failed run is an outcome of its own).
Build: sources 42d8d7d2225cb41b1fdfa27108ddee9269d4263b69bcd10d556fdd9c047c4ac1, Node v22.11.0, Playwright 1.65.1, browser 159.0.8154.6.

| page | variant | failed | sessions | screenshot | serialised page | both | init − base (ms) |
|---|---|---|---|---|---|---|---|
| keyframes | unstepped | 0 | 100 | 1 / 3 / 77 | 100 / 100 / 1 | 1 / 3 / 77 | 0.000 (100) |
| keyframes | init | 0 | 100 | 100 / 100 / 1 | 100 / 100 / 1 | 100 / 100 / 1 | 0.000 (100) |
| keyframes | base | 0 | 100 | 100 / 100 / 1 | 100 / 100 / 1 | 100 / 100 / 1 | 0.000 (100) |
| still | unstepped | 0 | 100 | 100 / 100 / 1 | 100 / 100 / 1 | 100 / 100 / 1 | 0.000 (100) |
| still | init | 0 | 100 | 100 / 100 / 1 | 100 / 100 / 1 | 100 / 100 / 1 | 0.000 (100) |
| still | base | 0 | 100 | 100 / 100 / 1 | 100 / 100 / 1 | 100 / 100 / 1 | 0.000 (100) |

The largest group of each stepped variant against the largest group of the unstepped control (tie: a side has two or more groups of the largest size, and so no largest group; n/a: a side has no successful run):

| page | variant | screenshot | serialised page | both |
|---|---|---|---|---|
| keyframes | init | tie | same | tie |
| keyframes | base | tie | same | tie |
| still | init | same | same | same |
| still | base | same | same | same |
