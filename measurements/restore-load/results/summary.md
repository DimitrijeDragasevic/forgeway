# restore-load summary

Full run: 5 series per arm and step, 10 copies each; 3 load VMs of 4 vCPUs. Host: 14 cores, 10 performance and 4 efficiency (hw.ncpu, hw.perflevel0/1.logicalcpu). Steps ran in a shuffled order per repeat (seed 1795765863 plus the arm and repeat), with 15 s of rest after each CPU step.

Figures are median [min-max] (n). A first answer is timed from just before the restore command to the first 200 from GET /state. The achieved load is measured over each series (from the settled reading to the end reading). The vCPU wait is the guest's own count and cannot show the host holding a vCPU off a core; the host rows (top and the load average) are the beside arm's measure of contention. See the README for each figure's source.

![first answer against achieved load](first-answer-vs-load.svg)

![vCPU wait against achieved load](vcpu-wait-vs-load.svg)

## Load in the restore VM

| figure | none | cpu-1 | cpu-2 | cpu-3 | cpu-4 | mem-40 | mem-60 | mem-80 |
|---|---|---|---|---|---|---|---|---|
| achieved load (plotted) | 0.01 [0.00-0.01] (5) | 1.00 [1.00-1.00] (5) | 2.00 [2.00-2.00] (5) | 2.97 [2.97-2.98] (5) | 3.72 [3.72-3.73] (5) | 47.79 [47.51-48.04] (5) | 65.49 [64.91-65.54] (5) | 82.28 [81.48-82.52] (5) |
| restore VM busy vCPUs besides any load in it, while the load ran alone | 0.01 [0.00-0.01] (5) | 0.00 [0.00-0.01] (5) | 0.00 [0.00-0.01] (5) | 0.01 [0.00-0.01] (5) | 0.00 [0.00-0.01] (5) | 0.00 [0.00-0.01] (5) | 0.01 [0.00-0.01] (5) | 0.01 [0.00-0.01] (5) |
| first answer, ms | 203.59 [141.88-321.97] (50) | 194.73 [128.80-297.63] (50) | 208.39 [148.26-278.79] (50) | 244.52 [165.35-326.55] (50) | 452.74 [269.32-546.21] (50) | 201.66 [176.41-306.28] (50) | 208.19 [154.12-260.52] (50) | 201.31 [135.45-386.79] (50) |
| vCPU run-queue wait to first answer, in the guest, ms | 0.16 [0.01-0.74] (50) | 0.42 [0.03-2.30] (50) | 2.03 [0.36-16.68] (50) | 15.68 [6.62-35.84] (50) | 211.28 [72.14-268.12] (50) | 0.12 [0.00-1.10] (50) | 0.11 [0.00-0.92] (50) | 0.10 [0.00-0.55] (50) |
| vCPU thread read after the first answer, ms | 0.00 [0.00-0.03] (50) | 0.00 [0.00-0.05] (50) | 0.00 [0.00-0.03] (50) | 0.00 [0.00-0.01] (50) | 0.00 [0.00-0.02] (50) | 0.00 [0.00-0.02] (50) | 0.00 [0.00-0.04] (50) | 0.00 [0.00-0.01] (50) |
| snapshot loaded to first answer, ms | 194.01 [130.19-311.53] (50) | 189.08 [121.86-290.03] (50) | 200.04 [138.59-271.28] (50) | 233.12 [153.97-317.33] (50) | 437.59 [250.24-528.72] (50) | 191.41 [169.73-299.25] (50) | 196.30 [139.75-249.93] (50) | 194.06 [129.95-377.77] (50) |
| restore VM busy vCPUs during series | 0.29 [0.24-0.30] (5) | 1.23 [1.21-1.23] (5) | 2.24 [2.21-2.24] (5) | 3.21 [3.19-3.21] (5) | 4.00 [4.00-4.00] (5) | 0.32 [0.28-0.32] (5) | 0.33 [0.32-0.34] (5) | 0.34 [0.29-0.35] (5) |
| restore VM stolen vCPUs during series | 0.00 [0.00-0.00] (5) | 0.00 [0.00-0.00] (5) | 0.00 [0.00-0.00] (5) | 0.00 [0.00-0.00] (5) | 0.00 [0.00-0.00] (5) | 0.00 [0.00-0.00] (5) | 0.00 [0.00-0.00] (5) | 0.00 [0.00-0.00] (5) |
| restore VM CPU pressure (some), % | 0.36 [0.27-0.41] (5) | 0.16 [0.12-0.21] (5) | 0.42 [0.31-0.55] (5) | 3.48 [3.17-3.54] (5) | 12.94 [12.40-14.19] (5) | 0.35 [0.29-0.39] (5) | 0.37 [0.35-0.43] (5) | 0.35 [0.32-0.37] (5) |
| restore VM memory pressure (some), % | 0.00 [0.00-0.00] (5) | 0.00 [0.00-0.00] (5) | 0.00 [0.00-0.00] (5) | 0.00 [0.00-0.00] (5) | 0.00 [0.00-0.00] (5) | 0.00 [0.00-0.00] (5) | 0.00 [0.00-0.00] (5) | 0.00 [0.00-0.01] (5) |
| host CPUs busy during series (top), mean % | 20.01 [18.12-23.39] (5) | 25.62 [24.18-28.00] (5) | 32.81 [31.33-34.34] (5) | 39.85 [38.99-40.55] (5) | 44.99 [43.80-46.20] (5) | 19.50 [17.90-20.43] (5) | 19.83 [18.64-20.60] (5) | 19.99 [18.43-22.00] (5) |
| host CPUs busy during series (top), busiest sample % | 24.40 [21.70-35.90] (5) | 31.80 [30.80-42.30] (5) | 39.00 [35.20-41.50] (5) | 45.30 [43.60-53.50] (5) | 52.20 [50.90-56.20] (5) | 24.50 [20.80-27.40] (5) | 26.20 [22.60-26.50] (5) | 25.30 [21.90-30.90] (5) |
| host cores busy during series (top) | 2.80 [2.54-3.27] (5) | 3.59 [3.38-3.92] (5) | 4.59 [4.39-4.81] (5) | 5.58 [5.46-5.68] (5) | 6.30 [6.13-6.47] (5) | 2.73 [2.51-2.86] (5) | 2.78 [2.61-2.88] (5) | 2.80 [2.58-3.08] (5) |
| host 1-minute load average after series | 4.33 [3.71-5.50] (5) | 4.23 [3.98-5.27] (5) | 4.97 [4.29-5.90] (5) | 6.04 [5.19-6.73] (5) | 5.46 [4.71-6.08] (5) | 4.36 [3.90-5.24] (5) | 3.91 [3.28-5.45] (5) | 4.14 [3.81-4.60] (5) |
| snapshot files' lowest page-cache share before series | 1.00 [1.00-1.00] (5) | 1.00 [1.00-1.00] (5) | 1.00 [1.00-1.00] (5) | 1.00 [1.00-1.00] (5) | 1.00 [1.00-1.00] (5) | 1.00 [1.00-1.00] (5) | 1.00 [1.00-1.00] (5) | 0.27 [0.00-0.29] (5) |
| copies | 50 | 50 | 50 | 50 | 50 | 50 | 50 | 50 |
| slow copies (>= 1000 ms or no answer) | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| failed copies (no answer) | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| copies with a vCPU wait over 1 ms (share of those read) | 0 (0%) | 5 (10%) | 41 (82%) | 50 (100%) | 50 (100%) | 2 (4%) | 0 (0%) | 0 (0%) |
| copies with a vCPU wait over 10 ms (share of those read) | 0 (0%) | 0 (0%) | 1 (2%) | 44 (88%) | 50 (100%) | 0 (0%) | 0 (0%) | 0 (0%) |
| copies with a vCPU wait over 100 ms (share of those read) | 0 (0%) | 0 (0%) | 0 (0%) | 0 (0%) | 47 (94%) | 0 (0%) | 0 (0%) | 0 (0%) |

## Load in VMs beside the restore VM

| figure | none | cpu-4 | cpu-8 | cpu-12 |
|---|---|---|---|---|
| achieved demand: load VMs' busy vCPUs (plotted) | 0.01 [0.01-0.05] (5) | 4.00 [4.00-4.00] (5) | 8.00 [8.00-8.01] (5) | 11.79 [11.76-11.82] (5) |
| host cores the load's work came to (work rate; a measured outcome) | 0.00 [0.00-0.00] (5) | 3.54 [3.48-3.57] (5) | 6.38 [6.33-6.43] (5) | 7.47 [7.21-7.58] (5) |
| restore VM busy vCPUs besides any load in it, while the load ran alone | 0.00 [0.00-0.01] (5) | 0.00 [0.00-0.00] (5) | 0.01 [0.00-0.01] (5) | 0.01 [0.01-0.01] (5) |
| first answer, ms | 210.63 [143.42-267.39] (50) | 198.34 [157.35-267.57] (50) | 265.29 [152.46-332.96] (50) | 337.58 [193.74-539.20] (50) |
| vCPU run-queue wait to first answer, in the guest, ms | 0.07 [0.00-0.54] (50) | 0.09 [0.00-1.05] (50) | 0.23 [0.02-2.91] (50) | 0.84 [0.06-8.68] (50) |
| vCPU thread read after the first answer, ms | 0.00 [0.00-0.03] (50) | 0.00 [0.00-0.03] (50) | 0.01 [0.00-0.06] (50) | 0.00 [0.00-0.09] (50) |
| snapshot loaded to first answer, ms | 205.34 [135.12-261.06] (50) | 192.25 [150.99-260.95] (50) | 257.43 [143.92-324.90] (50) | 316.15 [174.09-508.56] (50) |
| restore VM busy vCPUs during series | 0.29 [0.27-0.31] (5) | 0.25 [0.25-0.26] (5) | 0.33 [0.31-0.34] (5) | 0.35 [0.34-0.36] (5) |
| restore VM stolen vCPUs during series | 0.00 [0.00-0.00] (5) | 0.00 [0.00-0.00] (5) | 0.00 [0.00-0.00] (5) | 0.00 [0.00-0.00] (5) |
| restore VM CPU pressure (some), % | 0.34 [0.27-0.50] (5) | 0.22 [0.21-0.23] (5) | 0.44 [0.42-0.49] (5) | 0.70 [0.63-0.73] (5) |
| restore VM memory pressure (some), % | 0.00 [0.00-0.00] (5) | 0.00 [0.00-0.00] (5) | 0.00 [0.00-0.00] (5) | 0.00 [0.00-0.00] (5) |
| host CPUs busy during series (top), mean % | 19.01 [18.30-21.63] (5) | 46.18 [45.86-48.19] (5) | 75.15 [75.03-76.76] (5) | 98.92 [98.85-99.13] (5) |
| host CPUs busy during series (top), busiest sample % | 25.60 [24.40-29.00] (5) | 54.80 [50.60-58.30] (5) | 83.60 [81.40-85.80] (5) | 100.00 [100.00-100.00] (5) |
| host cores busy during series (top) | 2.66 [2.56-3.03] (5) | 6.47 [6.42-6.75] (5) | 10.52 [10.50-10.75] (5) | 13.85 [13.84-13.88] (5) |
| host 1-minute load average after series | 6.27 [4.32-7.92] (5) | 8.67 [7.58-11.28] (5) | 9.26 [8.58-10.18] (5) | 11.77 [9.33-18.88] (5) |
| snapshot files' lowest page-cache share before series | 1.00 [1.00-1.00] (5) | 1.00 [1.00-1.00] (5) | 1.00 [1.00-1.00] (5) | 1.00 [1.00-1.00] (5) |
| copies | 50 | 50 | 50 | 50 |
| slow copies (>= 1000 ms or no answer) | 0 | 0 | 0 | 0 |
| failed copies (no answer) | 0 | 0 | 0 | 0 |
| copies with a vCPU wait over 1 ms (share of those read) | 0 (0%) | 1 (2%) | 1 (2%) | 23 (46%) |
| copies with a vCPU wait over 10 ms (share of those read) | 0 (0%) | 0 (0%) | 0 (0%) | 0 (0%) |
| copies with a vCPU wait over 100 ms (share of those read) | 0 (0%) | 0 (0%) | 0 (0%) | 0 (0%) |

## Load VM calibration

One worker's work rate alone in each load VM, at the start and the end of the beside arm: mf-restore-load-1 2910 chunks/s mean, drift 0.9%; mf-restore-load-2 2918 chunks/s mean, drift 1.0%; mf-restore-load-3 2906 chunks/s mean, drift 0.6%.

## Checks

Failed checks: 0. Missing readings: 0. Failed copies: 0. Slow copies: 0. Off-target load readings during series: 0. Lost pins: 0.

### Notes

- step arm=invm step=mem-80 rep=1: /var/lib/mf-restore-load/snap.vmstate was 0.0% in the page cache before the series, under 99% (the memory load evicts it)
- step arm=invm step=mem-80 rep=2: /var/lib/mf-restore-load/snap.mem was 13.7% in the page cache before the series, under 99% (the memory load evicts it)
- step arm=invm step=mem-80 rep=3: /var/lib/mf-restore-load/snap.mem was 26.9% in the page cache before the series, under 99% (the memory load evicts it)
- step arm=invm step=mem-80 rep=4: /var/lib/mf-restore-load/snap.mem was 29.4% in the page cache before the series, under 99% (the memory load evicts it)
- step arm=invm step=mem-80 rep=5: /var/lib/mf-restore-load/snap.mem was 28.1% in the page cache before the series, under 99% (the memory load evicts it)
- the beside arm's largest measured demand was 12.17 busy vCPUs (the load VMs' 11.82 plus the restore VM's 0.35, step cpu-12 rep 2) on a host with 14 cores (10 performance and 4 efficiency); over that series top showed the host's CPUs 99% busy, about 13.8 of its cores. It stayed within the host's cores; that alone does not show that no vCPU waited for a core, since macOS places the threads and other host work shares the cores
- that demand exceeds the 10 performance cores, so on average some busy vCPUs ran on efficiency cores or shared a core; the run cannot pin them or tell which, and work rate also falls with a core's kind and clock

