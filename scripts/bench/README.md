# Planet benchmark scripts

Scripts that build the whole planet with planetore and with Planetiler on one EC2 instance and record each run:
time, CPU, memory (heap and mmap apart), disk I/O, stages, the tools' own statistics and, on request, profiles.
They are written for an arm64 or x86_64 instance with local NVMe instance store (e.g. a `*gd` type), Amazon Linux 2023
or Ubuntu, reached with AWS Systems Manager Session Manager, and run as root.

| Script | What it does |
|---|---|
| `setup.sh` | Once per instance: packages, an XFS file system over the instance store NVMe (RAID 0) on `/mnt/bench`, Rust, inferno, Amazon Corretto 25, planetiler.jar |
| `build.sh REF` | Builds planetore at a branch, tag or commit (a pushed branch works unmerged) into `/mnt/bench/bin/planetore-<commit>` |
| `fetch.sh` | Once: the dated planet PBF from `s3://osm-pds` (MD5 checked), and the other inputs of both tools; `--pbf FILE_OR_URL` uses a small extract instead |
| `planetore.sh REF LABEL` | A measured planet build with planetore (OpenMapTiles plugin schema) |
| `planetiler.sh LABEL` | A measured planet build with Planetiler (OpenMapTiles profile) on the same PBF |
| `run.sh -n NAME -- CMD` | Measures any command (the two above use it); a failed run gets `failure.txt` with the reason |
| `series.sh NAME -- 'STEP'...` | Runs steps one after another and records each (output, exit status, reason of a failure), copied to S3 after every step |
| `smoke.sh` | A few minutes' check of everything on a small PBF, with steps that must fail |
| `runner.py` | Used by run.sh: runs the command under `/usr/bin/time -v`, samples `/proc` every second, finds the stages in the log, runs perf |
| `summarize.py DIR...` | Markdown tables and an HTML report (timelines with the stages shaded, runs compared) |
| `ec2-user-data.sh` | EC2 user data: runs `setup.sh`, `build.sh main` and `fetch.sh` at first boot (or, in smoke mode, `smoke.sh` and powers off) |
| `ec2-smoke.sh` | From a laptop: a short-lived instance that runs `smoke.sh` and terminates itself; prints the result |

## Launching the instance

From a laptop with the AWS CLI and the Session Manager plugin. The planet is in us-east-1 (`s3://osm-pds`), so that
region downloads it fastest. The examples use r8gd.16xlarge (64 vCPU, 512 GiB, 2 x 1900 GB NVMe), which counts against
the "Running On-Demand Standard" vCPU quota; the X types (x2gd, x9gd) have their own quota, 0 by default. Check that the
type is offered there and that the quota covers it:

```bash
aws ec2 describe-instance-type-offerings --region us-east-1 --location-type availability-zone --filters Name=instance-type,Values=r8gd.16xlarge
```

```bash
aws service-quotas get-service-quota --region us-east-1 --service-code ec2 --quota-code L-1216C47A --query Quota.Value
```

Once: a bucket for the results and an instance profile that can use Session Manager and write to it (replace
`BUCKET`):

```bash
aws s3 mb s3://BUCKET --region us-east-1
```

```bash
aws iam create-role --role-name planet-bench --assume-role-policy-document '{"Version":"2012-10-17","Statement":[{"Effect":"Allow","Principal":{"Service":"ec2.amazonaws.com"},"Action":"sts:AssumeRole"}]}'
```

```bash
aws iam attach-role-policy --role-name planet-bench --policy-arn arn:aws:iam::aws:policy/AmazonSSMManagedInstanceCore
```

```bash
aws iam put-role-policy --role-name planet-bench --policy-name planet-bench-s3 --policy-document '{"Version":"2012-10-17","Statement":[{"Effect":"Allow","Action":"s3:PutObject","Resource":"arn:aws:s3:::BUCKET/*"}]}'
```

```bash
aws iam create-instance-profile --instance-profile-name planet-bench
```

```bash
aws iam add-role-to-instance-profile --instance-profile-name planet-bench --role-name planet-bench
```

Launch (Amazon Linux 2023 arm64, in the default VPC; it needs outbound internet and no inbound rules). The user data
prepares everything; the tags say where results go and what to build first:

```bash
aws ec2 run-instances --region us-east-1 --instance-type r8gd.16xlarge \
  --image-id resolve:ssm:/aws/service/ami-amazon-linux-latest/al2023-ami-kernel-default-arm64 \
  --iam-instance-profile Name=planet-bench \
  --block-device-mappings 'DeviceName=/dev/xvda,Ebs={VolumeSize=100,VolumeType=gp3,DeleteOnTermination=true}' \
  --metadata-options HttpTokens=required,InstanceMetadataTags=enabled \
  --user-data file://scripts/bench/ec2-user-data.sh \
  --tag-specifications 'ResourceType=instance,Tags=[{Key=Name,Value=planet-bench},{Key=planet-bench-s3,Value=s3://BUCKET/planet-bench},{Key=planet-bench-ref,Value=main}]' \
  --query 'Instances[0].InstanceId' --output text
```

Without a default VPC, add `--subnet-id` (a subnet with a route to the internet) and `--security-group-ids`. Connect when
it is up, and follow the preparation (a few minutes for the build, then the planet download) until it prints
`planet-bench: ready`:

```bash
aws ec2 wait instance-status-ok --region us-east-1 --instance-ids i-0123456789abcdef0
```

```bash
aws ssm start-session --region us-east-1 --target i-0123456789abcdef0
```

```bash
sudo tail -f /var/log/planet-bench-init.log
```

Terminate it when done (the instance store goes with it; the results are in S3):

```bash
aws ec2 terminate-instances --region us-east-1 --instance-ids i-0123456789abcdef0
```

## Trying it on a short-lived instance

Before a planet run, and after changing these scripts, check everything on a small instance that terminates itself.
From a laptop, in this repository (the instance takes the scripts from the pushed branch, so push first):

```bash
scripts/bench/ec2-smoke.sh --s3 s3://BUCKET/planet-bench --profile INSTANCE_PROFILE
```

It launches a c8gd.4xlarge (`--type`) with `ec2-user-data.sh` in smoke mode: setup, a build of `main` (`--ref`), the
inputs with the Sapporo fixture instead of the planet (`--pbf URL` for another extract), then `smoke.sh`: both tools,
a run under a memory limit, `--perf`, and two steps that must fail (an unknown ref, a run over its memory limit). It
checks what was recorded (runs, samples, cgroup memory, the limit, flame graphs, failure reasons, the instance store),
copies everything to `s3://BUCKET/planet-bench/smoke/<instance id>/`, and powers off, which terminates it. It powers
off after 45 minutes (`--max-minutes`) whatever happens, and Ctrl-C on the laptop terminates it. The script follows its
progress, then downloads the result to `./smoke-<instance id>/` and prints the checks; it exits 0 when all passed.
About 20 minutes, most of it the build and the downloads.

## On the instance

Connect from a laptop, become root and work inside screen, so that a dropped session (idle timeout, sleep) does not
kill a run:

```bash
aws ssm start-session --target i-0123456789abcdef0
```

```bash
sudo -i
screen -S bench
```

`setup.sh` installs screen (and tmux); before it has run, `dnf install -y screen`. Detach with `Ctrl-a d`, scroll back
with `Ctrl-a Esc`. After a disconnect, connect again and run `sudo -i` and `screen -dr bench`.

An instance launched with `ec2-user-data.sh` has the scripts in `/opt/planet-bench` and is prepared once the log says
`planet-bench: ready`; go straight to the runs. Otherwise, get the scripts from the branch they are on (no need to merge
it; run the same command again to update them):

```bash
mkdir -p /opt/planet-bench && curl -fsSL https://github.com/Kartore/planetore/archive/refs/heads/bench/planet-scripts.tar.gz | tar -xz -C /opt/planet-bench --strip-components=3 --wildcards '*/scripts/bench/*'
```

and prepare:

```bash
B=/opt/planet-bench
$B/setup.sh --s3 s3://BUCKET/planet-bench   # results are copied there after each run
$B/build.sh main                            # first build: a few minutes
$B/fetch.sh                                 # planet (~96 GB) + Natural Earth, water polygons, lake centerlines
```

The runs, one at a time:

```bash
B=/opt/planet-bench
$B/planetiler.sh base
$B/planetore.sh main base
```

Several in a row, left alone: `series.sh` runs them one after another and records each step (its output, exit status
and, when it fails, why: also when it fails before anything is measured), copied to S3 after every step. Build first
and give the commit, so that every planetore step uses the same one even if `main` moves:

```bash
$B/build.sh main                     # prints .../planetore-<commit>
$B/series.sh night -- 'planetiler.sh base1' 'planetore.sh <commit> base1' 'planetore.sh <commit> base2' 'planetiler.sh base2'
```

A failed step does not stop the others (`--stop-on-failure` to stop). `--poweroff` powers the instance off at the end
(it stops, losing the instance store; the record is in S3 by then). Ctrl-C stops the running step and skips the rest.
The record is in `/mnt/bench/series/<UTC time>_<name>/`: `status.md` (each step's result, time, run directories and
reason), `status.json`, `NN.log` (the output of step NN), and `report.html` and `summary.md` of the series' runs.

The instance profile needs `AmazonSSMManagedInstanceCore` and `s3:PutObject` on the bucket (the runs are uploaded with `aws s3 cp`, which needs no listing). The planet comes from the
public `s3://osm-pds` bucket (us-east-1) without credentials. **The instance store is lost when the instance stops**:
only what was copied to S3 stays.

## What a run records

Each run gets `/mnt/bench/runs/<UTC time>_<name>/` (`/mnt/bench/runs/latest` points to the last one):

| File | Contents |
|---|---|
| `meta.json` | tool, version, command, exit status, wall time, instance type, CPUs, memory, output size, cgroup memory peak |
| `env.txt` | `lscpu`, disks, THP, sysctls, ulimits, Rust/Java versions, binary commit and flags, the scripts' commit |
| `log.txt` | stdout and stderr, each line prefixed with the Unix time |
| `time.txt` | `/usr/bin/time -v`: wall, user, sys, max RSS, page faults, context switches |
| `samples.csv` | every second: CPU cores, RSS split into anon (heap) and file (mmap), threads, I/O of the process; system CPU and I/O wait, memory, disk MB/s; cgroup memory (page cache included) |
| `stages.csv` | when each stage started (planetore: `read …`, `osm pass 1`, `osm pass 2`, `osm multipolygons`, `sort`, `encode`; Planetiler: `osm_pass1`, `osm_pass2`, `sort`, `archive`, …) |
| `stats.json` | planetore's `--stats-json` (stage times, encode CPU per step, encode loop) |
| `gc.log` | Planetiler's GC log |
| `sar.bin`, `sar_*.csv` | sysstat for the whole machine (per-core CPU: `sar -P ALL -f sar.bin`) |
| `inspect.json` | `planetore inspect --json` of the output |
| `report.html` | the run's tables and timelines |
| `failure.txt` | when it failed: the reason (OOM kill from the kernel log, signal, or the error lines), also in `meta.json` |
| `perf/` | with `--perf`: per stage, `*.data`, `*.top.txt` (top functions) and `*.svg` (flame graph) |
| `planetiler.jfr` | with `planetiler.sh --jfr` |

RSS alone does not compare the two tools: both map their node stores and temporary data with mmap, and those pages
count as RSS. Compare `rss_anon` (heap) and `rss_file` (mmap) apart, and the cgroup memory for the total footprint.

The page cache is dropped before each run, and as root with systemd each run gets its own cgroup scope.

## Variations

```bash
$B/planetore.sh my-branch base                       # a pushed branch, compared with main
$B/planetore.sh main t32 -- --threads 32             # options of `planetore build` after --
$B/planetiler.sh t32 -- --threads=32
$B/planetore.sh main mem128 --mem-limit 128G         # memory capped by the cgroup (page cache counts)
XMX=100g STORAGE=mmap NODEMAP_STORAGE=mmap $B/planetiler.sh mem128 --mem-limit 128G
$B/planetore.sh main prof --fp --perf                # frame-pointer build, perf record 60 s into each stage
$B/planetiler.sh prof --jfr                          # Java Flight Recorder
BOUNDS=-11,35,32,72 $B/planetore.sh main europe      # only tiles of an area (the whole PBF is still read)
```

Profiling runs are slower; keep them apart from the runs whose times are compared. Set `PERF_DELAY` and `PERF_WINDOW`
(seconds, default 20 and 60) to move or widen the perf windows.

Planetiler defaults to the in-memory settings of its PLANET.md (`--storage=ram --nodemap-type=array
--nodemap-storage=ram`) with half of the memory as heap (`XMX`). planetore uses its `auto` settings, which scale with the
free memory (`--sort-memory auto` keeps up to a quarter of it), so a machine this size behaves differently from a small
one: cap the memory to see the other case.

Both read the same planet PBF and the same 22 Natural Earth tables and lake centerlines. The water polygons are the
same data in different files: Planetiler reads its `water_polygons.parquet`, the planetore schema the split
WGS84 Shapefile of osmdata.openstreetmap.de. Wikidata names are off in both.

## Results

```bash
python3 $B/summarize.py /mnt/bench/runs --html /mnt/bench/report.html
```

Or on a laptop, from S3:

```bash
aws s3 sync s3://BUCKET/planet-bench/runs ./bench-runs
python3 scripts/bench/summarize.py ./bench-runs --html report.html
```

The records of the series are in `s3://BUCKET/planet-bench/series/` (`status.md` first).

Compare the outputs (z0–12 first; all zooms decode every tile):

```bash
/mnt/bench/bin/planetore-<commit> compare --zoom 0-12 /mnt/bench/out/planetiler-base.pmtiles /mnt/bench/out/planetore-base.pmtiles
```

To look at the tiles, forward a port from the laptop and serve them on the instance:

```bash
aws ssm start-session --target i-0123456789abcdef0 --document-name AWS-StartPortForwardingSession --parameters '{"portNumber":["8080"],"localPortNumber":["8080"]}'
```

```bash
/mnt/bench/bin/planetore-<commit> serve /mnt/bench/out/planetore-base.pmtiles
```

Then open http://localhost:8080 on the laptop.

## Settings

Environment variables (`setup.sh` stores `BENCH_ROOT` and `BENCH_S3` in `/etc/planet-bench.env`):

| Variable | Default |
|---|---|
| `BENCH_ROOT` | `/mnt/bench` (data, tmp, out, runs, bin, src, tools below it) |
| `BENCH_S3` | unset: results stay on the instance |
| `PLANET_PBF` | `$BENCH_ROOT/data/planet.osm.pbf` |
| `PLANET_DATE` | newest; e.g. `261214` for `planet-261214.osm.pbf` (fetch.sh) |
| `REPO_URL` | `https://github.com/Kartore/planetore.git` |
| `PLANETILER_VERSION` | latest release (setup.sh), e.g. `v0.11.2` |
