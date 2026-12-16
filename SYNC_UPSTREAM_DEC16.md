# Sync upstream Dec 16 — status and porting plan

Date: 2026-12-16 (MYT)
Upstream: openkumite/openkumite main `25a50fdee4f59667627062cdd9c8f271edd8a8df`
Fork: Nachttttxd/openkumite, perf/round1-3 `1472bff5545a6518829fb7ce9bafcb32e4fdc4e3` (ledger 143)
Merge base: `beddd79141f2e3eefb7d33627e0397adc6e5a610`
Divergence: upstream 191 commits ahead of merge base, perf side 106 commits.
Branch: `sync/upstream-dec16` = exact upstream main + this plan doc only.
perf/round1-3 and main untouched. No Android build dispatched.

## What happened
- Server-side merge (GitHub merges API, upstream into perf) returned HTTP 409 merge conflict.
- Local clone/fetch tripped an execution-risk check, so local merge/checkout/build/test of the fetched tree was stopped. A real three-way merge + gate needs explicit user approval to process the fetched code locally, or must be done in CI/a trusted environment.
- Therefore this branch contains ALL official upstream updates exactly, but perf/Adreno work is NOT yet ported onto it. Do not claim synced+preserved.

## Conflict inventory (API tree diff vs merge base)
- Upstream changed 937 files; perf changed 79 files; 51 files changed on BOTH sides.
- Upstream tree grew 541 -> 1382 files (Cross-fight, eight games, restructure; e.g. app/src/ttt.rs deleted/moved upstream).
- Both-changed (51): .github/workflows/nix.yml, Cargo.lock, Cargo.toml, README.md,
  app/src/{android,art,datascreen,debug,hud,lib,menu,modes,packs,save,ttt}.rs,
  app/src/gamedata/mod.rs, app/src/hud/tag.rs,
  app/tests/{challenger,pause_freeze,shadows}.rs,
  crates/kumite_assets/src/lib.rs, crates/kumite_assets/tests/bad_files.rs,
  crates/kumite_game/Cargo.toml, crates/kumite_game/src/{bout,embu,hands,lib,sound,tag,tagface,vfx}.rs,
  crates/kumite_game/tests/{ball,embu,game,gon,tekken_tag}.rs,
  crates/kumite_render/Cargo.toml, crates/kumite_render/src/{lib.rs,shader.wgsl},
  crates/kumite_render/tests/{arcade,ttt}.rs,
  crates/kumite_sim/src/{ai,ball,data,dialect,input,lib,melee,objects}.rs,
  fuzz/Cargo.lock, packaging/android/AndroidManifest.xml
- Perf-only (28, portable as-is candidates): .github/workflows/{android,check}.yml,
  app/src/{ab_gate,anim_profile,filelog,preload,touchpad}.rs,
  crates/kumite_assets/src/probe.rs, crates/kumite_game/src/{pose_cache,probe}.rs,
  crates/kumite_render/src/{batched_statics,cell_cull,diag,draw_state,gpu_timing,pass_ops,sky_upload,sort_cache,sort_order,static_batch,strip_batch,test_gpu,vertex_stats,watchdog,write_probe}.rs,
  crates/kumite_render/tests/{crossover,glow,visible}.rs

## Porting order (once local processing approved)
1. Workflows first: restore android.yml (workflow_dispatch, signing secrets, cert pin ANDROID_CERT_SHA256) + check.yml; upstream has no android.yml. Verify no Android dispatch on push.
2. Render core: crates/kumite_render/src/lib.rs + shader.wgsl three-way merge. Preserve:
   - particle slim fix: fork V4 style (clip/uv/color/world) adapted to upstream fs_particle_soft_alpha which reads env.w/normal/world — upstream PR #619 version keeps env_uv()/fog_of()/cut_near() and v0.9.3 still force-closes on Adreno after logo, so port the slimmer variant and device-test before claiming fix.
   - bone split bones_lo81/bones_hi80 + bone() accessor; dpdx/dpdy removal in fs_floor_shadow.
   - perf_preset, batch_trim, texture_mips, loose cull, diag/probe modules (28 perf-only files).
3. App layer: app/src/lib.rs, ttt.rs (find upstream new home), android.rs, filelog Downloads logging, touchpad, preload.
4. Game/assets/sim both-changed files: take upstream structure, re-apply only perf hooks (pose_cache, probe).
5. Cargo.toml/lock: upstream versions win; re-add only perf deps. Regenerate lock in CI/trusted env.
6. Gate: fmt, clippy -D warnings, workspace tests (8 known UDP sandbox failures acceptable), wasm check. Then user-approved Android build + Adreno/Mali device test. No build before approval.

## Risks
- Upstream restructure means perf hooks may have no direct home; each both-changed file needs manual review.
- Local ledger144-164 work is not in perf/round1-3; port from snapshot after ledger143 base merge, separately.
- Adreno glitch (#418) unresolved; storage/static/full-upload candidates failed. Do not port ledger164 storage bones as a fix.

## Merge done 2026-12-16 (user approved local processing)
- perf/round1-3 (ledger143) merged into upstream main 25a50fd on this branch.
  Priority per user: force-close first, character glitch set aside.
- Particle: vs_particle/vs_particle_slim slimmer than upstream PR #619 —
  clip/uv/color/world/normal/env only, no env_uv()/fog_of()/cut_near().
- Downloads diagnostic logging (filelog + LOG menu) and android.yml
  (workflow_dispatch, signing secrets, cert pin) restored.
- Bone split 81+80 and dpdx/dpdy floor-shadow removal kept (already in
  ledger141/142); no new glitch work. Ledger144-164 local snapshot NOT
  ported yet (batch_trim/texture_mips/loose cull/OKM1/sentinel deferred).
- pose_cache module present but wiring into tekken shown_pose deferred.
- Gate: cargo check workspace all-targets OK; clippy -D warnings OK
  (after clippy --fix collapsible_if); kumite_render lib tests 277 pass
  (shader parse/validate fixed: ttt_light_nw normal, alpha_test threshold).
  Full workspace tests not run to completion locally (compile time);
  wasm check result recorded in the merge report.
- Next: user-approved Android build from this branch, Adreno cold launch
  (logo -> menu?) + Downloads log if it force-closes. That isolates
  whether slim particle fixes upstream-base startup.
