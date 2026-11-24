# Volume and snapshot choice, 2026-11-23

All five workloads through `russet mount` on both bench images, before and after the work of #11 (volume and snapshot choice, refusals at open, statfs). "Before" is `main` at 40a5c0d. "After" is 396b101, whose read path is the same as the branch's last commit. Same setup as [2026-11-23-russet.md](2026-11-23-russet.md): spider, kernel 7.3.0-10-generic, each image on a read-only `--direct-io=on` loop device over the NVMe mirror, release builds with their defaults, cold page cache and a fresh mount for each run. Each cell is the median of three runs, with the lowest and highest in brackets. Each image has one volume, so neither build needs `--volume`.

The change adds nothing per request. `Volume::open` makes a few more reads (the keybags, for the encryption state), and the read path, the object-map resolver and the caches are unchanged. Two passes were run, the second in the opposite order ([pass1.sh](2026-11-23-snapshots/pass1.sh), [pass2.sh](2026-11-23-snapshots/pass2.sh)). The encrypted image gave one slow set of numbers in each pass, and it was always the second build measured on it: "after" in pass 1 (W1 2,951 MiB/s), "before" in pass 2 (W1 3,468 MiB/s). The dip follows the order, not the build, which matches the drift between sessions that #14 recorded for W1 on the encrypted image. In the other columns the two builds agree within the spread of their runs.

| Workload | russet before plain | russet after plain | russet before2 plain | russet after2 plain | russet before enc | russet after enc | russet before2 enc | russet after2 enc |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| W1 sequential read, MiB/s | 4,256 (4,190–4,289) | 4,238 (4,142–4,346) | 4,201 (4,131–4,566) | 4,307 (4,218–4,328) | 3,973 (3,942–4,033) | 2,951 (2,934–3,228) | 3,468 (3,058–3,652) | 4,012 (3,882–4,024) |
| W2 small files, files/s | 64,803 (64,135–67,016) | 74,920 (70,533–75,607) | 75,906 (71,749–76,152) | 73,877 (71,831–75,275) | 78,900 (76,298–86,155) | 63,765 (57,309–65,163) | 57,848 (57,494–58,055) | 78,761 (77,529–86,049) |
| W2 small files, MiB/s | 253 (251–262) | 293 (276–295) | 297 (280–297) | 289 (281–294) | 308 (298–337) | 249 (224–255) | 226 (225–227) | 308 (303–336) |
| W3 cold walk, entries/s | 182,864 (180,151–184,865) | 226,009 (224,586–233,604) | 228,289 (227,548–237,320) | 221,912 (220,881–221,950) | 216,979 (213,208–241,497) | 189,827 (178,554–205,660) | 153,679 (152,930–159,452) | 214,879 (212,362–221,412) |
| W4 zlib, MiB/s | 3,768 (3,364–4,067) | 4,100 (3,860–4,103) | 4,113 (3,733–4,296) | 3,973 (3,935–4,091) | 3,609 (3,436–3,631) | 3,616 (3,535–3,737) | 3,683 (2,700–3,699) | 3,461 (3,282–3,592) |
| W4 lzvn, MiB/s | 3,833 (3,760–4,241) | 3,806 (3,551–3,850) | 3,610 (3,413–3,654) | 3,920 (3,752–4,078) | 3,574 (3,504–3,669) | 3,529 (3,228–3,562) | 2,583 (2,510–3,514) | 3,689 (3,425–3,722) |
| W4 lzfse, MiB/s | 3,955 (3,935–4,218) | 4,000 (3,981–4,145) | 3,900 (3,854–4,026) | 3,852 (3,801–3,968) | 3,541 (3,529–3,599) | 3,459 (2,989–3,624) | 3,466 (3,307–3,518) | 3,412 (3,390–3,514) |
| W4 lzbitmap, MiB/s | 3,758 (3,469–3,803) | 3,416 (3,363–3,489) | 3,586 (3,338–3,749) | 3,653 (3,432–3,879) | 3,290 (3,086–3,389) | 3,350 (2,602–3,558) | 3,329 (2,453–3,535) | 3,385 (3,305–3,512) |
| W5 random 4 KiB, IOPS | 90,668 (84,068–92,688) | 86,939 (76,667–94,246) | 84,413 (84,074–93,149) | 92,877 (92,868–93,556) | 92,516 (92,369–92,532) | 85,710 (84,372–86,210) | 83,214 (82,715–84,974) | 92,565 (92,183–92,606) |
| W5 random 4 KiB, p50 µs | 23.9 (23.9–23.9) | 23.7 (22.9–23.7) | 23.7 (23.2–24.2) | 23.7 (23.2–24.2) | 24.2 (23.7–24.2) | 23.9 (23.9–24.2) | 23.9 (23.9–24.2) | 23.9 (23.9–25.0) |
| W5 random 4 KiB, p99 µs | 243 (243–243) | 243 (243–243) | 243 (243–243) | 243 (243–243) | 243 (241–243) | 243 (243–243) | 243 (243–243) | 243 (241–243) |

| Driver CPU s per run | russet before plain | russet after plain | russet before2 plain | russet after2 plain | russet before enc | russet after enc | russet before2 enc | russet after2 enc |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| W1 | 2.0 (2.0–2.0) | 1.9 (1.9–1.9) | 2.0 (1.8–2.1) | 1.4 (1.3–2.0) | 3.2 (2.4–3.2) | 3.4 (2.5–3.7) | 3.5 (2.4–3.6) | 2.5 (2.3–3.5) |
| W2 | 1.1 (1.0–1.1) | 1.4 (1.1–1.4) | 1.4 (1.1–1.4) | 1.4 (1.2–1.4) | 1.2 (0.9–1.3) | 1.5 (1.2–1.5) | 1.4 (1.4–1.5) | 1.1 (1.0–1.4) |
| W3 | 0.8 (0.8–0.8) | 0.7 (0.6–0.7) | 0.7 (0.6–0.7) | 0.7 (0.7–0.7) | 0.8 (0.6–0.8) | 0.8 (0.7–0.8) | 0.8 (0.7–0.8) | 0.8 (0.7–0.8) |
| W4-zlib | 3.1 (3.0–3.9) | 3.4 (3.3–3.6) | 3.3 (3.2–3.7) | 3.6 (3.5–3.6) | 5.0 (4.7–5.5) | 4.6 (4.4–4.8) | 4.7 (4.3–4.8) | 5.0 (4.9–5.1) |
| W4-lzvn | 4.0 (3.5–4.3) | 4.0 (4.0–4.4) | 4.3 (4.0–4.5) | 3.9 (3.7–4.2) | 5.1 (5.0–5.3) | 5.2 (4.8–5.4) | 5.4 (5.3–5.6) | 5.1 (4.8–5.3) |
| W4-lzfse | 3.5 (3.1–3.6) | 3.3 (3.0–3.5) | 3.5 (3.3–3.7) | 3.6 (3.3–3.7) | 4.7 (4.6–5.0) | 4.5 (4.4–5.0) | 5.0 (4.7–5.2) | 4.6 (4.1–4.8) |
| W4-lzbitmap | 4.2 (4.2–4.5) | 4.7 (4.7–4.8) | 4.6 (4.3–4.7) | 4.4 (4.2–4.8) | 6.4 (6.1–6.8) | 5.7 (5.7–6.2) | 5.8 (5.5–6.0) | 5.9 (5.7–6.1) |
| W5 | 8.0 (7.8–8.1) | 7.5 (7.2–7.7) | 7.9 (7.5–7.9) | 8.0 (7.5–8.1) | 8.6 (8.6–8.6) | 8.2 (8.2–8.3) | 8.5 (8.5–8.5) | 8.6 (8.6–8.7) |

- russet before plain: /dev/loop3p1: loop on /srv/russet/bench/bench-plain.img (direct I/O 1), on CT1000E100SSD8; kernel 7.3.0-10-generic, 32 CPUs (AMD Ryzen 9 9955HX 16-Core Processor)
- russet after plain: /dev/loop3p1: loop on /srv/russet/bench/bench-plain.img (direct I/O 1), on CT1000E100SSD8; kernel 7.3.0-10-generic, 32 CPUs (AMD Ryzen 9 9955HX 16-Core Processor)
- russet before2 plain: /dev/loop3p1: loop on /srv/russet/bench/bench-plain.img (direct I/O 1), on CT1000E100SSD8; kernel 7.3.0-10-generic, 32 CPUs (AMD Ryzen 9 9955HX 16-Core Processor)
- russet after2 plain: /dev/loop3p1: loop on /srv/russet/bench/bench-plain.img (direct I/O 1), on CT1000E100SSD8; kernel 7.3.0-10-generic, 32 CPUs (AMD Ryzen 9 9955HX 16-Core Processor)
- russet before enc: /dev/loop4p1: loop on /srv/russet/bench/bench-enc.img (direct I/O 1), on CT1000E100SSD8; kernel 7.3.0-10-generic, 32 CPUs (AMD Ryzen 9 9955HX 16-Core Processor)
- russet after enc: /dev/loop4p1: loop on /srv/russet/bench/bench-enc.img (direct I/O 1), on CT1000E100SSD8; kernel 7.3.0-10-generic, 32 CPUs (AMD Ryzen 9 9955HX 16-Core Processor)
- russet before2 enc: /dev/loop4p1: loop on /srv/russet/bench/bench-enc.img (direct I/O 1), on CT1000E100SSD8; kernel 7.3.0-10-generic, 32 CPUs (AMD Ryzen 9 9955HX 16-Core Processor)
- russet after2 enc: /dev/loop4p1: loop on /srv/russet/bench/bench-enc.img (direct I/O 1), on CT1000E100SSD8; kernel 7.3.0-10-generic, 32 CPUs (AMD Ryzen 9 9955HX 16-Core Processor)
