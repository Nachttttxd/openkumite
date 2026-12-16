# Experimental crossover

Play a mixed match on desktop, Android or the web. Pick fighters from two different games in either order.
Both slots accept Tekken 3, Tekken Tag Tournament, Tekken 4, Virtua Fighter 4 Evolution,
Dead or Alive 2 Hardcore, Bloody Roar, Bloody Roar 2 and Bloody Roar 3. Use a keyboard, controllers or touch controls. Either side can also be CPU controlled.

Open [Game data](../README.md#assets) in OpenKumite, or run `openkumite --game-data`.
Convert your chosen games and arena into the same asset root. For example, a DOA2 fighter
against a BR3 fighter on the DOA2 rig only needs the DOA2 and BR3 packs. Tekken 4 arenas load directly from the Tekken 4 pack.

Choose **Cross-fight** on the Game data screen. Select a game, fighter, costume
and control type for each side, then choose an arena and **Fight**. Use Next page
and Previous page for larger lists. Picking the game already on the other side swaps
both fighters and outfits while leaving control assignments in place. P2 starts on CPU.
Escape returns to the picker. For direct launches use the commands below.

Pass the directory marked `ROOT` below to `--assets`. These are the individual pack locations.

```
ROOT/                       (installed Tekken 3 data, or ROOT/packs/t3/assets/)
ROOT/packs/ttt/assets/
ROOT/packs/vf4/assets/
ROOT/packs/t4/assets/
ROOT/packs/doa2/assets/
ROOT/packs/br1/             (also needs BR2)
ROOT/packs/br2/             (with engine/tables.okt)
ROOT/packs/br3/             (with manifest.json, models/, game/ and audio/)
```

With the BR3 pack installed, every Cross-fight uses BR3’s mirrored life bars, timer,
name plates and round markers. A red strip holds the damage from a combo for 60 ticks
after the last hit, then drains. Only BR3 fighters get the BR3 Beast gauge.
These graphics come from your converted disc. Both players can use different HUD packs online.

Tekken 3 supplies the announcer and round calls when installed. It also supplies
the bars if BR3 is absent. The game looks for Tekken 3 media in `ROOT/packs/ttt/assets/t3/`,
`ROOT/packs/t3/assets/`, `ROOT/t3/` and `ROOT/` in that order. Use `--hud-assets PATH`
to override the Tekken 3 search path. The built-in HUD works without either presentation pack.

If voices or camera data are missing, use **Convert again** to refresh the relevant pack.
T4 voice fixes require converter pack format 13 (or the
converter’s `refresh_voices` example for an existing pack). VF4 entrance cameras require
VF4 converter pack format 10 (or its `export_cameras ELF OUTPUT` example to refresh
`assets/gameplay/cameras.json`).

## Two-player netplay

### WebRTC rooms

1. On each device, select the same fighters in the same order, outfits and arena in **Game data → Cross-fight**. Both devices need the same build and matching game data.
2. Choose **Online** and enter the same room code of 1 to 16 letters or digits. Use the on-screen keys or a keyboard. **Done** keeps your entry.
3. Set **Server** to a Matchbox signalling endpoint reachable by both players. The default `ws://127.0.0.1:3536` works for two clients on one computer running `matchbox_server`. For separate devices, use a shared address. A page served over HTTPS needs `wss://`.
4. Choose **Host as P1** on one side and **Join as P2** on the other. Each side plays one fighter. Online play overrides the local CPU selections for this match.

The room pairs two peers. It checks the build, lineup and pack data before starting.
Only inputs and session messages travel between devices. No game data is sent.
If a room times out, check the server, player roles and lineup, then reconnect.
Some networks block direct peer connections. The game does not provide a public relay.

On desktop, add `--online ROOM --signal ws://HOST:3536` to both crossover commands and
`--host-room` to the P1 command. Leave off `--ai` and direct UDP options.

### Direct UDP

The desktop CLI also supports direct UDP sessions between two players.
Use matching builds, disc conversions, player order, costume selections, stage,
starting positions, round count, timer and intro options. Copy the same match
arguments on both machines, including the spelling of names. Only the networking
flags and local paths need to differ. Each player supplies their own converted data.

For a test on one computer, start these in separate terminals.

```sh
openkumite --assets ROOT --mode crossover --player doa2:kasumi --opponent br3:jenny \
  --stage doa2:stage36 --net-player 0 --net-local 7010 --net-peer 127.0.0.1:7011
```

```sh
openkumite --assets ROOT --mode crossover --player doa2:kasumi --opponent br3:jenny \
  --stage doa2:stage36 --net-player 1 --net-local 7011 --net-peer 127.0.0.1:7010
```

For two computers, replace each loopback address with the other computer’s reachable
IPv4 address. The peer port is the other player's local port. The first peer
uses the P1 controls and the second uses P2. The session displays connection
status and ping. It has no matchmaking, relay or automatic port forwarding.
Both players must be human. Pause and unilateral rematches are disabled during
the session. Close both windows to change the lineup.

The engine exchanges inputs through GGRS and compares checksums periodically.
A detected mismatch stops the session. There is no pre-match transfer of files.
To check rollback locally, omit the three peer options and pass
`--net-synctest 3`. A capture with `--report result.json` includes the network
frame, checksum, number of resimulated frames and status.

## PlayStation Bloody Roar

Choose the four imported fighters with `br1:fox`, `br1:mit`, `br1:gre` and `br1:uri`,
or a BR2 character such as `br2:yugo`. Add a one-based costume number if needed.
BR1 uses the existing BR1 import inside the BR2 controller and requires both conversions.
A BR2 selection only needs BR2. Pick a supported arena separately.

```sh
openkumite --assets ROOT --mode crossover --player br1:fox --opponent br2:yugo:2 --stage doa2:stage36 --ai 2
```

Both use guard, punch, kick and Beast in that order (U I O P or J K L H).
Use `b` in `--p1` or `--p2` scripts for Beast. BR3 also accepts `b` for its `p+k` chord.
The gauge at each player's lower corner marks the transformation threshold at halfway.
The controllers run their own input, CPU, forms, animation and hit spheres. The match
handles displacement, collisions, health, ring-outs and replay. Incoming strikes
map into native hit reactions. Use punch and kick together (`p+k`) at close range for
a standing throw. Dedicated PS1 arenas and the original PS1 sound banks are
outside this mode.

## Bakuryu against Yoshimitsu

Convert your BR3 disc through **Game data** in OpenKumite. The US and European editions use the same
pack directory. Keep the DOA2 Hardcore and TTT data in the same asset root.
You control Bakuryu on the right. The CPU controls Yoshimitsu. Choose a DOA2 arena with `--stage`.

| Stage | Arena | What changes during the fight |
|---|---|---|
| `doa2:stage44` | Night rig | Machinery turns around the deck and lightning illuminates the fighters. |
| `doa2:stage38` | Sunset rig | The same machinery and storm run under a warm sky. |
| `doa2:stage36` | Octagonal cage | The gate closes and fence panels move out of the camera’s way. |

The rigs use the converted height grid and 54 wall segments. The deck rises from a shallow pool to the railing.
Feet leave ripples and limbs breaking the surface throw up spray. The water follows the displayed pose through
transformations, throws and replays. It has no damage effect. All three arenas keep their walls intact and
contain knockback and throws. The camera follows the throw partner through lifts and landings.

Cross-fight plays the DOA2 music about 7.7 dB lower on all three stages so voices
and impacts stay clear. Standalone DOA2 retains the original mix. The
`--music t3:jin` override uses its own volume.

With a BR3 opponent, omitting `--stage` selects the night rig if the pack includes its storm data,
then the cage if available, then `ttt:yoshimitsu-a`.

```sh
cargo run --release -p openkumite -- \
  --assets ROOT --mode crossover \
  --player ttt:yoshimitsu --opponent br3:bakuryu --stage doa2:stage44 --ai 1
```

| Bakuryu on player 2 | Keyboard |
| --- | --- |
| Walk toward or away from the opponent | Left or Right |
| Step sideways | Up |
| Guard standing or crouched | J or Down + J |
| Punch or kick | K or L |
| Advancing punch or kick | Toward + K or L |
| Crouching punch or low kick | Down + K or L |
| Transform when ready or perform a Beast attack in Beast form | H or K + L together |
| Hyper Beast at full charge | H + J or K + L + J |

The change runs for 49 BR3 ticks. Both players continue to act and the round clock keeps
running. Stand close and the burst can hit. The fighter’s script controls when the human and
Beast models alternate. The ring contracts, the burst spreads over the floor and the electricity
follows the joints. Replay uses the recorded poses and effects without repeating the sound.
The opening, KO replay and next round fade in over 30, 10 and 15 frames.

The Beast gauge on the BR3 fighter’s side uses the BR3 pack’s `game/image00/ISSHIKI/GAGE.TI` artwork.
The match starts at 7,680 energy, enough to transform. **BEAST CHANGE!!** and then
the animated button show that you are ready. The yellow strip starts empty at that
threshold and flashes at 15,359. In normal Beast form the strip shows both charges
together. It flashes yellow and white every two simulation frames.

Human fighters gain energy over time, through contact and by guarding. Gains triple
at 19% health or less. In Beast form, hits consume energy and part of the damage
can heal. A light hit can empty the gauge without ending Beast form. A knockdown or
throw can then break it. When a throw empties the gauge and knocks the fighter
down, the return ring starts as the opponent releases them. It fades during
recovery and reappears in the replay. The first charge refills in blue. Normal Beast form and
remaining charge carry into the next round.

At maximum energy, add Guard to the change input for Hyper Beast. The gauge disappears
at the burst. Energy drops by 21 units per BR3 tick after the change. When it expires or the round ends, the
fighter returns to human form and the gauge stays unavailable until a rematch.

Space pauses, Enter starts
a rematch and Escape exits. Omit `--ai 1` to play locally against a second person or use
`--ai 2` to control Yoshimitsu. For an exhibition, use `--ai 1,2`.

Choose any of the 14 BR3 fighters by name or three-letter pack code. For example,
`--opponent br3:BAK:2` uses Bakuryu's second costume. Costumes are numbered 1 to 3.
A P2 script uses `p` for punch, `k` for kick, `g` for guard and `p+k` for the Beast button.
Use `p+k+g` at full charge to request Hyper Beast. Release between taps. For example,
`--p2 "p,n*12,p,n*70"` gives Jenny two punch inputs. The command script decides whether
the second punch can follow the first. Standing still can auto-guard a high strike. Walking
forward leaves the fighter exposed.

With `--ai 2`, the chosen fighter runs `CHR/<code>/0010.SEQ` at skill 255 out of 255.
BR3 shifts positive choice weights halfway toward their mean, keeping unavailable
options disabled. The native CPU keeps its decision seed across throws and rounds.
A fresh match starts from the original seed. The guest runs BR3’s guard and hit
recovery cleanup even when the Cross-fight referee handles collisions.
It reads the opponent’s distance, attack timing, posture and health through a BR3 stand-in.
A scripted seat takes priority and returns to the CPU after its last input.
The JSON report includes `br3.energy`, `br3.ready`, `br3.beast`, `br3.hyper`, `br3.spent`,
`br3.native_cpu`, `br3.tick_rate`, the native action number in `br3.action` and the zero-based
motion tick in `br3.motion_frame`. During entrance and result clips the action can be null.
`replay_start` records the match frame at the transition to the last KO replay.

Against a BR3 guest, Tekken Tag keeps its crossover opening tactics and uses
`gamedata/ai.json` to choose follow-up inputs during attacks. Its CPU sees the
guest’s position, facing and chest height through a stand-in. `cpu_decisions[0].tag_inputs`
counts frames of native input. Older Tag packs without CPU tables keep the existing
crossover commands.

### How cross-game contact works

Each fighter reads the opponent’s last completed frame, advances its own controller and
publishes a pose, stance, attack and body volumes. The shared match resolves walls, both
sides of a trade, health and round results. It confirms both attacks before applying either
reaction. DOA2 can use the striking limb to choose a hold. For a standing throw
in BR3, use guard and punch together (`g+p`) at close range.

BR3 supplies live joint matrices, strike and hurt spheres, hit windows, damage, stun,
cancels, guard reactions and Beast state. The crossover runs at 60 Hz. The US BR3 program
advances 60 times per second and the European program advances 50 times. On a repeated
frame the adapter saves short button presses for the next update. Replay stores the
displayed pose and hit events so it can play them at half speed without running the CPU again.

When a strike starts a linked Beast Drive, BR3 directs both roles until the opponent
lands. Cross-fight maps the second motion onto the opponent’s skeleton and counts the
scripted hits at the disc’s own rate. Bakuryu can circle Yoshimitsu while Yoshimitsu
reacts in place. For Tekken Tag opponents the hold follows the hip sockets, and the
costume’s extra joints follow the arms and legs through the spin, landing and replay.
If a hit ends the round, the replay waits for the landing. The first
confirmed strike still uses the normal contact rules, so a miss cannot start the pair.

BR3 supplies the camera for its throws and linked Beast Drives. Cross-fight
keeps its own effects. The original cinematic effects and full voice scripting
remain in the main Bloody Roar 3 game.

### Checking the disc timing

These observations come from Jenny in her first costume in the European PS2 game's Practice
mode (SLES-50203). Ages count from one at the start of the move. The first active tick
indicates when contact is possible. The other fighter's position, stance and guard decide
whether the attack lands.

| Input | Native action | First active tick | Base damage out of 200 |
| --- | ---: | ---: | ---: |
| Punch | 144 | 9 | 9 |
| Kick | 160 | 11 | 20 |
| Second punch in the string | 295 | 10 | 10 |
| Beast change | 190 | 23 | 5 |

The change hit window closes after tick 28. Run the timing tests with a local export,
then use the GPU suite for the roster, throws, guards, energy and replay checks.
The GPU tests also require the TTT, VF4, DOA2 and HUD data described above.

```sh
BR3_EXPORT=ROOT/packs/br3 cargo test --locked --release -p kumite_game --lib crossover::br3 -- --include-ignored
OPENKUMITE_ASSETS=ROOT cargo test --locked --release -p openkumite --test br3_crossover -- --ignored --test-threads=1
```

## Paul against Yugo

Record a one-round CPU exhibition with both entrances and the victory after the replay.

```sh
openkumite --assets ROOT --mode crossover --player ttt:paul --opponent br3:yugo \
  --stage doa2:stage44 --ai 1,2 --rounds 1 --size 640x360 --frames 5700 --video fight.mp4
```

The BR3 guest plays one set of entrance, round-win and match-win sequences per fighter.
Each uses the converted animation and the character’s sound bank at the ticks traced in
BR3. The crossover camera tracks the moving model and leaves room for the winner banner.
For example, Bakuryu flips on entry. Yugo’s Beast match victory switches to his human
model at tick 46 and continues the spin. A round win keeps the current form and energy
until the next round’s usual reset. Use `--rounds 2` for first to two and increase the
recording limit to cover the extra rounds.

## Paul against Akira

```
cargo run --release -p openkumite -- \
  --assets ROOT --mode crossover \
  --player ttt:paul --opponent vf4:AKI --stage t4:statue \
  --rules crossover-v1 --ai 2
```

Omit `--ai` for two keyboard players, or use `--ai 1,2` for a demonstration.
This AI is a deterministic exhibition controller, not either game's original CPU opponent.
It observes the opponent with a ten-frame reaction delay, chooses character-specific
native commands, and closes to the intended move's range. Standing guard encourages
throws and lows; crouching discourages throws; visible recovery encourages quick
punishment; launched opponents invite jab-string follow-ups. Recent choices receive
less weight, so the CPU does not cycle a fixed list or repeat its longest move.
It guards in finite intervals, avoids retreating into known ring edges or walls,
gets up through ordinary inputs, and turns before
attacking when caught back-facing. Native command acceptance, recovery, hitboxes,
throw pairing and damage remain authoritative. `--report` includes `cpu_decisions`
for checking policy activity alongside actual hits, blocks, throws and motions.
The seed is fixed for reproducible demonstrations; this is not frame-perfect defense.
Tekken Tag Yoshimitsu chooses from 17 opening commands. He can dash in, use
`qcf+1` from a distance or try `u+2` against a deep crouch. He leaves two frames
between command attempts and can act as soon as his native recovery allows.
He still sees opponents with a ten-frame delay.

The CPU checks which move actually started before tapping the next button.
The jab can become `1,2,1,4`. After a right punch he can choose `2,3` or
`2,d+3` against standing guard. A mid can lead to `d/f+1,1,1` or
`d/f+1,2,d/b+2`, and a kick string can end in `4,4,4` or `4,4,2`.
He can break off longer strings under pressure. Range, blocking and interruption
still determine which hits land. Human and scripted seats keep their own inputs.

Directional inputs follow the opponent when the fighters exchange sides. A hit interruption
clears the pending sequence. Fighters without a dedicated profile use basic punch, kick and low inputs.

A T4 fighter under `--ai` is not driven by this exhibition: Tekken 4's own CPU (`kumite_sim::t4::cpu`, 0x1C3D90)
plays it at VS BATTLE's level with the default GAME DIFFICULTY (mode 2, MEDIUM, ARCADE's last stage), picking its
own strings, juggles and follow-ups from its cancel lists. Its opponent is a stand-in (crossover decision): side 1 of
the T4 fight, a fighter of the same move list standing where the foreign fighter stands, with its health. It lies
down when the foreign fighter is down and stands again when it does; while a foreign strike is live it plays the
list's blow of the same level and nearest damage from that blow's first active frame; the T4 fighter's own blows give
it T4's reaction (the same native reaction choice a foreign blow on the T4 fighter takes). The stand-in is never
drawn, heard or hit-tested.

| Fighter | Exhibition commands |
| --- | --- |
| Yoshimitsu | `qcf+1`, `u+2`, `d/f+1`, `d/f+2`, `d/f+4`, `u/f+4`, `f+3`, `f+4`, `d/b+3`, `d+4`, `1+3`, `2+4`, `d+1`, `d/b+2`, `4`, `1`, `2` |
| Paul | `qcf+2`, `d/f+2`, `d+4`, `qcb+4`, `u/f+4`, `1,2` |
| Akira | `214P`, `46P`, `2K`, `K+G`, `43P`, `P,P` |
| Jin | `f,n,d,d/f+2`, `d/f+1`, `d+4`, `b+2,1`, `u/f+4`, `1,2,3` |
| Jacky | `6P`, `4K`, `2K`, `K+G`, `6P+K`, `P,P,K` |
| T4 Hwoarang | `3,3,3,3`, `4,4,4,3`, `d+3,4`, `2+4`, `d/f+2`, `f+4`, `d+4`, `u/f+4`, `1,2` |
| Goh | `P+G`, `4P+G`, `3P+G`, `6P`, `3P`, `4P`, `2K`, `6K`, `P,P` |
| T4 Nina | `d/f+2`, `f+1+2`, `d+4`, `b+4`, `u/f+4`, `1,2` |
| Sarah | `6P`, `P+K`, `4K`, `2K`, `K+G`, `P,P,K` |

VF4 directions use relative numpad notation (`6` forward, `4` back, `2` down).
These are actual pad sequences passed to each game's command decoder; the AI
does not force animations or damage. Manual controls already reach these moves.
The report's `attacks_observed` lists the actual active motions, including
whiffs, so a requested special that failed to come out is not counted.

| Controls | P1 | P2 |
|---|---|---|
| Movement | W A S D | Arrows |
| Tekken buttons 1–4 | U I O P | J K L H |
| Guard, punch, kick | U I O | J K L |
| Beast change or Beast attack | P or I + O | H or K + L |

Space pauses, Enter restarts the match and Escape exits. Losing window focus pauses and releases held keys.
Both `--p1` and `--p2` use the selected fighter’s command notation. A match leaves the selected main game
and progression records unchanged. Use `t3:NAME[:COSTUME]`, `ttt:NAME[:COSTUME]`, `t4:NAME[:BUTTON]`
or `vf4:CODE`. For example, swap `--player br3:jenny --opponent vf4:JDK` to reverse their positions.
Arena names or IDs use `t4:NAME`, `t4:ID`, `ttt:NAME/ID`, `doa2:stage36`, `doa2:stage38`, `doa2:stage44` or `vf4:NAME/CODE`.

```
openkumite --assets ROOT --mode crossover --player ttt:jin \
  --opponent vf4:JAK --stage vf4:aquarium --ai 1,2
```

Crossover tests both fighters’ moving volumes throughout each frame. The earliest valid
contact sets the impact point for the hit spark. Guard height, stance, invulnerability and
the attack’s active frames still determine whether a strike can land.

VF4 arenas share the standalone renderer's geometry, stage and fighter lighting,
fog, shadows and animated textures, with their own music. Both fighters sweep
against the original collision polygons and stand on the stage's floor height.

On Dural’s Stage (`--stage vf4:DUR`), the difference in remaining life controls
the direction and speed of the moving tunnel. The platform and ring-out boundary
stay in place. Both standalone VF4 and Cross-fight use the scenery in
`assets/stages/effects/evoef_dur.glb` from the VF4 pack. If only the platform
appears, use **Convert again** to refresh an older pack.

Open edges and low-fence gaps now share ring-out judging for both games. A ring-out
awards the round without clearing the loser’s health, plays the ring-out announcement,
and continues through replay and the winner’s native celebration. Rome’s breakable
panels rebound the first knockdown inside, then allow passage through that opening.
Broken panels are shown during live play and replay, and reset each round. Foreign
fighters retain their own falling motions while the shared floor lowers outside the ring.

For the requested T4 Hwoarang / VF4 Goh demonstration on TTT Jin-B:

```
openkumite --assets ROOT --mode crossover --player t4:hwoarang \
  --opponent vf4:JDK --stage ttt:jin-b --music t3:jin --ai 1,2
```

Goh's converted code is `JDK`. `--music t3:jin` selects Jin's arranged Tekken 3
stage track from the HUD asset pack. Hwoarang runs the T4 move-list controller and
renders the T4 rig, fingers and attachment physics; he does not use TTT moves.

For T4 Nina versus Sarah on VF4's enclosed Arena, with the arena's own music:

```
openkumite --assets ROOT --mode crossover --player t4:nina \
  --opponent vf4:SAR --stage vf4:ARE --ai 1,2
```

T4 fighters retain their native local simulation height while their models and
contact volumes are placed on the VF4 stage floor, including raised platforms.

## Dead or Alive 2 fighters

### Kasumi vs. Jenny

Use the same packs as for Yoshimitsu vs. Bakuryu. Choose `--player doa2:NAME[:NN]` with
`--opponent br3:NAME[:COSTUME]`. This example records a single CPU round at 360p on the sunset rig.

```sh
openkumite --assets ROOT --mode crossover --player doa2:kasumi --opponent br3:jenny \
  --stage doa2:stage38 --positions -0.92,0,0.92,0 --ai 1,2 --rounds 1 \
  --size 640x360 --frames 5500 --video Kasumi-vs-Jenny-360p.mp4
```

For a live match, omit `--frames` and `--video`. Choose `--ai 2` to play Kasumi, `--ai 1`
to play Jenny or omit `--ai` to share a keyboard. Kasumi can guard with U, throw with U + I
and hold with Back + U. A scripted DOA2 player uses `g`, `p` and `k` in `--p1` or `--p2`.
The CPU resumes when the script ends if its seat is in `--ai`.

DOA2 measures the time to recover from each strike in copies of its own fight. The BR3
runtime receives the incoming strike and selects Jenny’s guard or hit reaction.
The match report gives the DOA2 seat in `doa2.seat` and the CPU settings in `doa2.native_cpu`
and `br3.native_cpu`.

### Tekken vs. DOA2

`--opponent doa2:NAME[:NN]` (for example `doa2:kasumi`, costume `NN`, default 00) puts a
Dead or Alive 2 Hardcore fighter in the second seat. Use the same value with `--player` for the first seat. It needs `ROOT/packs/doa2/assets/`.
This example pairs Kasumi with T4 Jin on the VF4 Arena.

```
openkumite --assets ROOT --mode crossover --player t4:jin \
  --opponent doa2:kasumi --stage vf4:ARE --ai 1,2
```

The fighter runs `kumite_game::dead_or_alive::doa2`'s own two-sided simulation (`action::crossover::Cross`): its side 0
is the fighter, side 1 a stand-in with the same fighter's tables that each frame stands where the
foreign fighter stands. Crossover decisions for DOA2 rules with no counterpart:

- A foreign blow is replayed by the stand-in as one of the fighter's own attacks of the same level
  (high, mid, low) and knockdown, one her holds catch (hold kind 0..5, not DOA2's "miss" codes
  0xFFEB.. / 0xFFF5..), of the same limb (a T4 blow's volume ends at a hand or a foot: move word 11
  byte 0), with the damage nearest the foreign one. A proxy knocks down when DOA2's own reaction to it
  landing lays her down (state 0xC; a crumple staggers first) before she stands again. A knockdown takes
  the proxy whose reaction lifts her hips (bone 2) by the share nearest the foreign reaction's own (a T4
  reaction motion's hips, track 4): a launch for a launch, a blow down or a crumple for one. DOA2's own hit code then picks the
  reaction, the guard or a hold (back + FREE). The match's damage, not the proxy's, is taken. Each
  blow of a foreign string gets its own proxy (a new move, or a windup again after live frames).
- A hold catches as in DOA2: the hit task (0x278790) tests her hold's spheres (state 5, +0x39 1)
  against the foreign fighter's hurt volumes, and the next frame's hold test (0x2C1A68) takes the
  stand-in's blow (its holdable window, +0x49 1). A blow already held is not also judged as a hit.
- A hold that catches a foreign blow, and a throw (FREE+P) that reaches the foreign fighter, play
  DOA2's paired action against the stand-in; its pose is retargeted onto the foreign fighter, the
  damage is the stand-in's.
- The selected arena provides the floor and boundaries for both seats.
  DOA2 danger zones, falls and tiers are outside this mode. VF4's Arena (ARE) has four enabled
  walls 10 m tall at 5.0 m (as Aquarium's glass): no ring-outs there, in VF4 itself as here. Open
  stages such as NOH ring out either fighter. VF4 judges ring-outs in the fight only; after it, a
  foreign fighter whose root walks off the ring floor (a winner in the K.O.) falls to the floor
  outside, as the loser does.
- In entrances and results (frames with the pad idle) her CPU takes no turn either (+0 1).
- DOA2 health 240 maps to the match's 10000 (rounded up, so only the match's 0 is DOA2's 0). At 0 the game's own
  K.O. runs: 0x2D51E0 ends its round, scene 2 (0x2C7A8C) takes the loser down and lets only the winner act, and her
  reaction ends in the K.O. fall. The match owns the K.O.'s length, replay and win, so DOA2's K.O. scene is held
  there. A time-up loser has no DOA2 motion and keeps standing.
- DOA2 directs its own throws and holds. Its entrance plays its own motion with a front camera
  that follows the way her hips turn. Her win is DOA2's own: 0x2C7648 turns her to the point her win
  pose's view faces (0x21EBE0; without its push off the walls, as the match keeps her place) and the
  camera's mode 11 (0x224F40) plays that view record's distance, height and field of view (without its
  roll, as OpenKumite's DOA2 mode draws it). A T4 winner gets T4's match-won result camera (mode 7,
  shot 6) under its win move's own camera. Sounds are the fighter's move-script sounds.
- Her head looks 0.1 over the foreign fighter's head bone (0x295BB8 reads the foe's bone 1): the
  stand-in's head is put there each frame, as the game reads it before it poses the stand-in. A T4
  fighter's look-at (0x18B5E8) turns to the other fighter's head (DOA2 bone 1, TTT's head push
  sphere); a VF4 opponent gives none and keeps the 1650 mm over its root.
- Her parts keep DOA2's own lighting formula but take the VF4 arena's lights; the arena's ambient
  counts by half, as VF4 materials take a share of it. Her drop shadow is the VF4 fighters' kind
  (her opaque triangles flattened on the floor). She raises no TTT landing dust.
- With the DOA2 seat in `--ai`, DOA2's own CPU plays her (`kumite_game::dead_or_alive::doa2::cpu`, 0x2040C8).
  Against BR3 the CPU uses VS difficulty 2 at stage index 2 (level 6). It chooses strings,
  follow-ups, guards and holds from the opponent’s actions and carries its random sequence
  into the next round. A fresh match resets the sequence. Other matchups retain normal
  VS difficulty. With AI off, the pad drives her.
  The DOA2 startup timer tells BR3 how long remains before contact. Strike volumes
  appear only on live frames.
  A T4 opponent plays with Tekken 4's own CPU (above).
- DOA2's own CPU: what it reads of its foe is the stand-in, kept in step with the foreign
  fighter each frame (crossover decisions):
  - place and facing: the foreign root and forward (so the distance [64E45C] is theirs); its
    height is the stand-in's own (the foreign view gives no root height);
  - health: the foreign health in DOA2's 240;
  - guard and crouch: the stand-in's pad holds FREE while the foreign fighter guards and down
    while it crouches, so the game's input code sets its guard and crouch fields;
  - an attack (state 2 / 3, its action, level +0x4E, phase +0x39): a foreign blow is played by
    its proxy (the fighter's attack of the same level and knockdown with the nearest damage, as
    above), timed so the proxy's first active frame (+0x39 1) is the foreign blow's first live
    frame: a T4 blow is seen from its first frame (`View::windup`, the frames left to word 12's
    first live frame) and the proxy begins when as many frames remain as its own startup, or is
    run ahead on a copy when fewer remain; a blow seen only when live (TTT, VF4) starts its proxy
    at its first active frame. The proxy then runs to its end (its recovery, +0x39 2);
  - down (state 0xC): the stand-in goes down (the fighter's first action of state 0xC) when the
    foreign fighter is down, and stands as the round started when it is up again;
  - her blows that land on the foreign fighter land on the stand-in too, in the next frame, by
    the game's hit code: it plays DOA2's reaction to that blow (a stagger, a launch, state 9 in
    the air, a fall), or its guard while the foreign fighter guards; the CPU's juggles and
    follow-ups read it.

## Crossover rules

Both controllers retain their own command recognition, move timing and animation
rig. A shared 60 Hz match resolves swept strike volumes against the other rig,
normalizes damage against each game's full health, applies high/mid/low guard
rules and counter damage (a lying fighter is reached only by VF4's down attacks and by
the Tekken blows whose own hit mask has the lying bit 4, as T4's 0x1A5C08 and TTT's
0x800442A4 test it: most lows and many mids), and owns the clock, score, body separation and T4 wall
and floor constraints, VF4 collision planes or the DOA2 arena walls. The match
uses native body push spheres to separate overlapping poses, in addition to a
minimum root distance. Attacking VF4 spheres are excluded from body push, and
standing fighters give space to a grounded fighter getting up. The camera
tracks the fighters together and removes foreground scenery from their sightlines
on enclosed stages. T4 arenas and the three DOA2 arenas have no ring-outs.

Reaction selection across the two games is experimental: an external hit maps to
a native reaction family. Tekken reactions use their native pushback curves, turned off straight away
by the attacking Tekken move's own direction (TTT's reaction-entry angle, T4's reaction record +0x1C.. by
class), not by the stand-in move's; VF4
uses its reaction launch overrides, character weight, gravity and landing/get-up
controller. Counter-hit knockdowns and recovery read the source attack data. This is not a claim
that the two original games have equivalent balance or physics. Standing throws use native grab windows, paired motions, damage frames and escape commands. The authored victim pose is retargeted onto the opposing fighter while preserving its proportions; it returns to its own knockdown/get-up controller on release. VF4 P/K map to Tekken 1/2 for throw escapes; Tekken 1+3 or 2+3 map to VF4 P+G. The exhibition AI also attempts native throws. Ground/crouching grabs, reversals, tag partners, projectiles and original CPU AI remain outside this experiment.
The finish uses T3's result call policy and announcer, 90 live KO frames and a
half-speed replay, including the T4 costume attachment state captured on each
frame. Round resets also reset those attachments. The winner then plays its own TTT/T4/VF4 victory motion and
winner camera. Paired T4 victories retain the authored result-entry options and
reaction-record partner: Hwoarang’s sitting victory drives both synchronized
222-frame motions, retargets the opponent role onto the VF4 fighter, keeps that
fighter visible, and advances the original camera and sound commands. VF4
retargeting keeps its procedural spine bend; paired celebrations fit the
winner’s seat and legs against the opponent’s posed mesh, with foot placement
and a continuous knee bend. These presentation contacts do not change combat
hitboxes, damage, or the authored animation clocks. Completed
VF4 KO collapses hold their final authored pose rather than blending into a
recoverable ground idle with a different body heading. Replay camera framing remains shared, rather than reproducing
every original replay camera variant. Hit, guard, heavy-hit and landing effects use the existing TTT particle
paths, atlases, character sheets and hit lighting. The HUD uses Tekken 3's
life bars, draining trails, timer digits, round gems, name plates and round text. Move audio uses the existing converted sound data. VF4 motion voice events resolve through
the fighter’s own voice bank or streamed line; T4 voice lines use the corrected 0x28-byte
converter rows and native random attack/damage voice choices. Captures include both fighters’ voices. Paused controllers clear their sound events during paired actions, preventing repeated samples during VF4 throws. Foreign non-launching hits cannot
activate T4’s counter-window float. Complete cross-game impact mapping remains follow-up work. Browser and Android have no crossover
launcher in this milestone.

Validated on macOS with Paul/Akira on Statue and Jin/Jacky on Aquarium. The owned-pack
test exercises strikes and guards in both directions, neutral Tekken guard, a KO
from actual strikes, wall containment, timeout scoring and rematch. It also checks launch/landing/get-up, native victory playback, and T4 command
timing against the regular T4 controller, T4 victory-pose retention, and a complete
Nina/Sarah match on a raised VF4 floor. Replay poses are checked against their
live frames, including costume attachments. Boundary tests cover open edges, New York gaps,
closed walls, Rome’s break/recovery/opening sequence, preserved health and round reset. It checks
each exhibition command on both screen sides against its expected native motion,
and checks that autonomous play uses varied attacks from both fighters. The sparring
demo is not a test of complete move-list accuracy.

## Fighter size

For every new fighter, costume or scale change, check the original public
profile and the converted standing skeleton. Update the [height table and
source links](fighter-heights.md) and run the full picker check below. Keep
other editions and missing figures explicit. The profile helps spot unit
and identity errors. Gameplay keeps the original rig.

The adapters share metres. TTT simulation positions are divided by 1000;
VF4 converted models, rig and motion channels already use metres. T4 needs
an additional standing-skeleton calibration when crossing into this space.
Standalone T4 and the converted packs keep their native authored units.

The original manuals give [Paul 187 cm](https://db.hfsplay.fr/files/2019/09/03/Tekken_Tag_Tournament_BDjFYry.pdf#page=15)
and [Akira 180 cm](https://db.hfsplay.fr/files/2019/09/02/Virtua_Fighter_4_-_Evolution_WpvqV87.pdf#page=13).
The owned packs measure 1.867037 m for Paul's standing opaque body (sole to
crown, excluding the separate alpha hair layer) and 1.799978 m for Akira
(sole to the top of `o_face`). This agrees within 3 mm with their profiles;
their body-height ratio is 1.0372 versus the reference 1.0389.

Do not normalize a fighting-pose bounding box to the profile height: that would
enlarge bent-knee fighters and change their reach. At the initial neutral pose,
the full mesh tops are 1.813 m for Paul and 1.667 m for Akira. Paul's hair layer,
Akira's headband and their different knee/spine poses make that silhouette gap
larger than their 7 cm profile difference. The owned-pack test checks the standing
body measurements and live skeleton scale across movement and strikes. It does
not claim that every fighter/costume has been calibrated.

T4 Hwoarang exposed a separate mismatch: his standing head-to-ankle span is
1.524220 m at the old conversion, versus 1.442000 m for the same TTT fighter.
The crossover now derives a fixed ratio from these bind skeleton landmarks
(head and both ankles): 0.946058 for Hwoarang, about a 5.4% reduction. This
excludes hair and shoes and never resizes a fighter according to a crouched pose.
The launcher applies the same calibration before uploading either seat's
vertices. The shared Tag reference spans are measured in metres and checked
against the converted packs. They are independent of which packs a peer has
mounted. Eddy uses his own reference on Christie's third model. Fighters
without a comparable rig and models with invalid landmarks keep native units.
The network handshake includes the scale and the rig revision.

This ratio applies at the T4 adapter boundary to rendering, attack/defense/body
volumes, movement, incoming force limits, throw placement and retargeting,
entrance/throw/victory cameras, floor sampling and replay. The shared stage
geometry and VF4 fighter keep their existing metre coordinates. Owned tests
cover Hwoarang/Goh and Nina/Sarah, including a translated raised floor, contact
volumes, native command timing and paired throws. The capture report records
`t4_body_scale` so videos can be traced to their actual calibration.

Tekken 4's EXTRA FIGHTERS (TTT fighters in T4's own fights) go the other way:
the TTT fighter is drawn and hit at `kumite_game::tekken::t4::TTT_SCALE`, 1.0293, about
its feet. That is the median, over the 14 fighters both packs have, of T4's
head-to-ankle span over TTT's (0.984 .. 1.073 by fighter). The common multiplier
preserves the relative sizes of the TTT fighters. The owned-pack test `ttt_scale_is_the_packs_median`
checks the constant.

The standalone PS1 Bloody Roar renderer uses 300 native units per scene unit.
Cross-fight uses 256 native units per metre for both games. One conversion
of 300/256 at the arena boundary preserves each fighter's proportions in
human and Beast form. BR1 meshes already use 1/256 and the native renderer
applies 256/300, so their net mesh scale is 1. BR2 meshes use 1/300 and their
net scale is 300/256. Only local lengths scale. The arena origin, floor and
the other fighter's world-space hip anchor stay fixed.

This calibration comes from the converted standing skeletons. A BR2 pelvis
at 243 or 271 native units sits at 0.949 or 1.059 m, within 2 mm of the same
fighter in BR3. This holds for ten of the eleven shared human rigs. Stun's
268-unit pelvis is about 13 mm lower than in BR3 and keeps that difference.
The same conversion covers displacement, contact spheres, grab range, paired
poses and throw cameras. Peers compare the scale before starting a match.
Capture reports list `psx_scene_scale` for each seat.

To compare the standing hip joints in all three converted packs, run
`OPENKUMITE_ASSETS=ROOT cargo test --release -p kumite_game --lib ps1_standing_hips -- --ignored`.

Tag poses identify knees and elbows by the joints carrying the feet and hands
when a costume reverses the usual twist nodes, as on Jin's model 702.

The [DOA2 manual](https://db.hfsplay.fr/files/2020/01/09/Dead_or_Alive_2_Limited_Edition_Jap_jKaVij0.pdf#page=29)
lists Ayane at 157 cm and [Kasumi at 158 cm](https://db.hfsplay.fr/files/2020/01/09/Dead_or_Alive_2_Limited_Edition_Jap_jKaVij0.pdf#page=19).
On the US Hardcore disc all eight Ayane costumes have a
1.2768 m head-joint to ankle span, shared with Kasumi. The converter copies
the coordinates of all 23 bone offsets per skeleton from the executable
(table at 0x52ED40). Costumes, footwear and posture change the silhouette.
The original skeleton sets each fighter's proportions.

Run the full picker through the live loader with all eight converted packs
and a graphics device using the following command.

```
OPENKUMITE_ASSETS=ROOT cargo test --release -p openkumite --lib crossover_roster_stature -- --ignored --nocapture
```

DOA2 needs no calibration. Its unit is the metre. Against the profile heights of the
[Dreamcast manual](https://archive.org/download/Dead_or_Alive_2_2000_Tecmo_US/Dead_or_Alive_2_2000_Tecmo_US.pdf#page=11)
(Kasumi and Ayane 5'2", Lei Fang 5'4", Jann Lee 5'8", Tina 5'9", Hayabusa 5'10", Zack
5'11", Bass 6'5"), the converted models' standing opaque meshes (sole to crown; the hair is
painted on the head) measure 0.940 to 1.065 of them, 1.007 on average: DOA2 draws its cast
closer in height than the profiles (Bass 1.838, Kasumi 1.651), not in another unit. Kasumi's
head joint stands 1.387 m over her soles, the crossover's T4 Jin's (TTT-calibrated, above)
1.553 m. Their ratio is 1.120. The Tag and Japanese DOA2 profiles give
180 / 158 = 1.139. The US manual rounds Kasumi to 5′2″ (157.48 cm). Their full meshes, Jin's hair
spikes included, are 1.816 m and 1.651 m. In the fight Jin looks taller still because
Kasumi's DOA2 stance is deep (bent knees) and his T4 stance is upright; both are their
games' own motions. `t4_jin_and_doa2_kasumi_stand_at_their_profile_ratio` checks these
heights.

Scaling each DOA2 fighter to its profile height was tried (#585) and dropped; DOA2 keeps its own size.
Rendered at the fight's first frame on ARE, after every transform, both fighters stand 4.82 m from the
camera, so perspective does not favour either. Jin's top is 1.700 m and Kasumi's 1.388 m: DOA2's stance
holds her at 0.84 of her standing height, T4's holds him at 0.94. Their heads differ in the models
themselves: chin to crown, Jin's is 0.240 m and Kasumi's 0.200 m (both about 0.154 m wide). Jin's hair
spikes add about 0.28 m of depth around his head. Shrinking Kasumi to 5'2" (0.954) did not make her
miss more (85% of her live attacks still made contact, against 83%), but it cut her longest combo
opened on an unguarded Jin from 6 hits to 2.

Foreign grapple poses also solve T4 procedural shoulder, elbow and wrist helpers
after retargeting and during the return to native motion. Without that solve,
forearm skin retained the upper arm's direction while its elbow bent; the owned
regression checks both forearms throughout Goh's three throw commands.

## Repeatable captures

```
# Simulate, then save one rendered frame and match statistics.
openkumite --assets ROOT --mode crossover --ai 1,2 \
  --frames 600 --shot crossover.png --report crossover.json

# Render a 30-second, 60 FPS MP4 with captured audio.
openkumite --assets ROOT --mode crossover --ai 1,2 \
  --frames 1800 --video crossover.mp4 --size 1280x720 --report crossover.json
```

`--round-time SECONDS` (1–600, default 60) and `--rounds WINS` (1–9, default 2)
set match length. `--quit-after FRAMES` stops a windowed session after simulation
frames; paused time does not count. `--mute` disables audio.

Scripted pads override the AI for that seat. P1 accepts the existing Tekken
`--p1` syntax. P2 accepts `--p2 'n*60,p,n*29,k,n*90'`: `l/r/u/d/g/p/k`, `+`
for simultaneous buttons, and `*N` to repeat. The final scripted pad remains held;
end with `n` to release it. `--positions x1,z1,x2,z2` overrides spawns in metres
and rejects positions outside the T4 walk grid, VF4 walls or DOA2 boundary.

The owned-pack integration test is opt-in:

```
OK_CROSSOVER_ROOT=ROOT cargo test --release -p kumite_game --test mixed_match -- --ignored --nocapture
```

Time-up results skip the KO replay. A decisive time-up shows the losing fighter's native defeat motion with the existing non-KO result camera, then starts the winner's native pose and camera from their first frame. Raised floors offset the result camera. A tied time-up keeps both native stances animated, calls DRAW, and starts another round without awarding a win. Paired-pose overrides are cleared before results.

When `--ai` is enabled for a seat, its `--p1`/`--p2` script is a finite input prefix; AI resumes after it ends. Without AI, scripts keep their final input held. This permits repeatable native-command openings followed by autonomous exhibitions.

Before the first round, each fighter plays its entrance alone.
BR3 and DOA2 use crossover cameras for these shots. The VF4 director uses the three
motion/camera alternatives exported from `SLUS_206.16` at `0x5703a0`; T4 uses its
converted `intro` move chains and camera tracks, and TTT its round-start alias
and team camera. The round clock, input scripts and exhibition AI wait for the
entrances and READY sequence. Later rounds go straight to READY. `--no-intros`
skips the entrances for short diagnostics.

Throw retargeting decodes the authored **partner's** costume rig. VF4 costumes
can have different joint orders even for the same fighter; using the attacker's
rig for the victim palette turned Goh's pelvis into a thigh helper and inverted
the receiving fighter. The regression checks the victim's pelvis and torso
through the grip, roll, landing and recovery in both facing directions.

Rear contacts preserve VF4's native rear-reaction heading and airborne facing. T4
classifies the foreign opponent's current side before its normal throw cancel walk,
allowing the authored rear throw instead of reusing the front-throw branch. Owned-pack
tests cover strikes and grabs from both screen sides at several close distances.

Evolution CTRL back-facing tests read F+0x1d0 (confirmed in SLUS-20616
`rob_info_sub`, 0x20e278–0x20e298); the earlier-layout F+0x1ec alias remains
supported. Mapping the Evolution field lets forward taps select the converted
`VFX_TA_DTURN` instead of repeatedly dashing with the fighter facing away.

### Throws, cameras and foot placement

All eight games can start and receive standing throws. Once a throw connects,
one controller advances both roles on its own clock and supplies the damage
events. The other fighter follows the partner's motion on their own skeleton.
The adapter matches the hip sockets and limb directions while preserving bone
lengths. Release returns control to the other fighter's game for recovery.
Ground throws, crouching grabs and reversal chains are outside this coverage.

Between paired actions, VF4 Evolution's two-fighter camera follows separation
and hip height with its normal tracking delay. The renderer checks the displayed
head, pelvis, hands and feet of both fighters. It can move the camera back or
adjust the framing to keep a lifted partner in view and the lens above the floor.

The attacker's game directs the shot during a paired action. Tekken 3 and Tag
use the Tekken throw camera, T4 uses its event director and VF4 uses pelvis
tracking or a throw curve. DOA2 supplies the throw or hold camera including roll.
BR1 and BR2 use the PS1 fight camera from the shared BR2 runtime. BR3 supplies
its view and field of view during throws and linked Beast Drives.
VF4 requires converter pack format 11 for authored cuts. Camera poses are
saved with replay frames, and the view eases back over 12 frames after
release along an orbit that preserves camera distance. Crossing fighters
exchange screen sides without forcing the normal camera through a half-turn.
Native T4 camera coordinates already include the foreign arena floor; it must
not be added twice. TTT camera samples use a local floor and translate the
finished shot once, so ground anchors and body samples stay consistent. The VF4 camera sampler is also compared
against live PS2 eye, target, FOV and roll values from Goh's rear throw.

T4 reinitializes its dormant fight-camera state on the current paired actors
when a crossover grab links. This prevents a throw after a long walk from
starting at the previous throw's location. A regression compares every shot
before and after translating both fighters five metres across the arena.

Foot placement uses the selected arena's ground under each ankle. The shared
two-bone IK solver adjusts the pelvis, knee bend and foot tilt while keeping
the animated ankle clearance. Tekken 3 and Tag retain their mesh-specific sole
probes on terrain meshes. Raised feet fade out of the correction. Airborne and
downed fighters and retargeted partner poses keep their authored motion.
This pass affects rendering only. Hit detection, damage and rollback use the
original simulation poses.

With a GPU and all eight converted packs under `OPENKUMITE_ASSETS`, run the
following checks. One fighter from each game throws and receives in each of
the 28 game pairings. The ramp test checks ankle displacement and the match
checksum for those eight fighters.

```sh
cargo test --release -p openkumite --lib -- all_games_throw_and_receive_in_both_seats all_guest_legs_follow_a_ramp --ignored --test-threads=1
```

After the entrances, READY advances both fighters' native preparation poses
instead of freezing them. T4 uses the converted round-call control time
(151 frames), VF4 keeps its standing animation active, and TTT plays its short
round-start alias through to recovery. Controls, hit resolution, input-script
positions, the CPU and the round clock wait until preparation finishes.
Native preparation sound cues remain enabled.

T4 facial animation requires converter pack format 14 (`faces` in each fighter
JSON), or its `refresh_faces DISC PACK/assets` example. The Rust controller
plays the original expression commands and independent facial tracks during
entrances, fights and celebrations. Blinking and face state are retained in
replay snapshots, and the same path also applies in native T4 matches.

Foreign strike force is separate from health damage and reaction selection.
VF4 exports horizontal impulse ceilings derived from attack class energy at a
shared 70 kg reference mass. Standing/block slides use VF4's friction; launch
travel uses its class angle/energy, capped at 1.2 m for crossover balance. TTT
pushback and air drift share one displacement budget; T4 applies it to native
pushback. Damage, vertical launch trajectories and authored throws are unchanged.
These limits are a crossover balance policy, not a claim of identical physics
between games. Native same-game fights have no foreign impulse limit.

A lethal foreign strike retains its hit-reaction category. In T4, a normal
punch follows the native reaction's health-zero cancel into the KO collapse;
zero health must not select an unrelated knockdown attack and upward tumble.
The regression tracks actual hip height throughout Goh's finishing punch,
including normal and counter hits, rather than relying only on the air flag.

The exhibition CPU gives Goh a grappling preference: P+G, 4P+G and 3P+G,
closing after observed standing blocks and maintaining close range. Hwoarang
prefers Machine Gun Kicks (3,3,3,3), Blizzard Kicks (4,4,4,3), and Smash Low
Right (d+3,4), with input holds and gaps from T4's command-list demonstrations.
Native hit, recovery and throw rules still decide whether they connect; delayed
observations, defense and repetition penalties remain in effect. Owned-pack
tests verify the complete kick sequences, distinct linked throws, and actual
CPU match outcomes rather than counting only requested commands.

## Adding a fighter controller

1. Register the game and its converted packs in the catalog. Add any secondary pack dependency to
   [Lineup](../crates/kumite_game/src/crossover/registry.rs). Check that the game works on both sides
   with only those packs and the arena installed.
2. Implement the native calls in [Fighter](../crates/kumite_game/src/crossover/participants.rs).
   Each tick starts from the other player's last completed view. Publish the native hurt,
   body and strike volumes in metres, plus facing, health, guarding and grounded state.
   Return external contact to the native reaction code. Run collision resolution once per match.
3. Supply the named rig joints in [retarget](../crates/kumite_game/src/crossover/retarget.rs).
   Exercise both human and transformed poses when supported. A controller that can initiate
   paired moves also supplies its authored partner pose. Check the victim's release position.
4. Add the display state to [replay](../crates/kumite_game/src/crossover/replay.rs) and all mutable
   simulation state to [rollback](../crates/kumite_game/src/crossover/rollback.rs).
   A replay needs the pose being shown. A rollback needs enough state to reproduce subsequent
   inputs, including partial ticks, pending commands, RNG state and script memory.
5. Register selection in the [picker](../app/src/games/crossover/selector.rs) and loading in
   [the shared loader](../app/src/games/crossover/load.rs). Load meshes and sounds before
   simulating. Add a representative fighter to the two integration matrices below.

With all eight conversions and a GPU, set `OPENKUMITE_ASSETS` to the root above.
The mixed-match suite also reads `OK_CROSSOVER_ROOT`. Run these at the repository root.

```sh
export OK_CROSSOVER_ROOT="$OPENKUMITE_ASSETS"
cargo test --release -p kumite_game --test mixed_match -- --ignored
cargo test --release -p kumite_game --lib psx_guest_moves -- --ignored
cargo test --release -p openkumite --lib crossover_picker -- --include-ignored
cargo test --release -p openkumite --test br3_crossover -- --ignored --test-threads=1
```

The ordered matrix checks a representative from each game in both seats. The rollback
test forces corrections during scripted actions. These tests complement the data-free
selection and driver tests in CI. They cannot establish full move or visual parity.
