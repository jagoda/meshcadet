# ADR-0017 — Power-Off and Low-Power State: A Hardware Latch on One Board, Software Deep Sleep on the Other

- **Status:** Not planned (2026-11-29) — design retained as a recorded
  option, not pending work. See §Status update.
- **Deciders:** Maintainer design review
- **Supersedes:** ADR-0014 §D4 clause 5 ("deep sleep is permanently out") and
  its two restatements (§D5 row 2 and the "Implementing deep sleep in any
  form" bullet in §Out of scope), **scoped to boards whose radio DIO1 is an
  RTC-capable GPIO** — which is every board except the T-Deck Plus. See D2.
  ADR-0014 §D4 clause 5 carries a one-paragraph note pointing here; the other
  two places are read as scoped by that note and are not edited.
- **Implements:** ADR-0016 §D6's capability-driven-feature pattern (D7 here),
  on ADR-0016 §D1/§D2's compile-time board-fact data model. **Design only:
  no part of this ADR is implemented** — see §Status update.
- **Depends on:** ADR-0016 slice (d) — a Heltec target has to exist before a
  Heltec-only capability can be compiled into anything. This ADR schedules no
  part of that slice and does not re-plan it.
- **Consumes:** the EC190708 / carrier investigation recorded during the
  prior power-off reconnaissance. That investigation produced no document in
  this tree, so its conclusions are restated under §Context and its *unknowns*
  are enumerated in §What could not be determined rather than quietly
  discarded.
- **Code:** None. This ADR is docs-only — no firmware, `firmware-core`,
  `sdkconfig`, `firmware/src/pm.rs`, protocol or host change accompanies it. It is the
  contract an implementing leg would argue against in its own artifact, the same
  posture ADR-0014 takes toward its campaign legs.

## Status update (2026-11-29)

**Decided: not implemented, and not planned at this time.** The Heltec's true
"off" is the **hardware** route — hold **PWR ~3 s**, which cuts power through
the EC190708 one-button load switch. Firmware has no input to that part
(§Context), so there is no firmware half of "off" to build, and the app
relies on the hardware cut.

**This design is kept as a recorded option, not as pending work.** It is the
specification to pick up if standby current ever becomes a real requirement:
reviewable, decision-complete, and explicitly not a queue item, a milestone or
anything a reviewer should expect code for.

**Why.** The standby win only matters on battery, the implementation carries a
shutdown-sequencing hazard — dropping the FEM LDO while CSD is still high
back-powers the FEM through the SoC's output drivers (D3) — and the
battery-life case for it has not been made.

**What stays true without it.** The hardware facts this record established do
not depend on the tier existing: the EC190708 is the only true zero and is
outside firmware's reach, D3's stop-radio → CTX-low → CSD-low → LDO-off order
is already the contract the radio's TX exit path follows, and D4's "never hold
GPIO0" rule is what would keep any future tier wakeable. ADR-0014 §D4 clause
5's exclusion continues to describe shipped behaviour on **both** boards —
neither has a software sleep. D2's scoping stays a statement about the pin
facts (the clause's premise is board-specific), not a commitment to build the
tier on the Heltec.

## Context

### Two boards, two different meanings of "off"

| | T-Deck Plus | Heltec V4 (+ touch kit) |
|---|---|---|
| Power switch | a physical latch: the user moves it, the device is off | an **EC190708** one-button load switch: holding **PWR ~3 s** cuts power in hardware |
| Firmware input to that cut | none — nothing for firmware to do | **none** — firmware has no line into the EC190708 |
| Can the board be turned off on USB? | — (nothing here changes it) | **No.** PWR gates only the battery, so with USB attached the device cannot be turned off at all |
| Software-reachable minimum | the DFS idle floor (ADR-0014 §D8) | **deep sleep with every controllable rail off** |
| Wake source from that state | — | **USER button (GPIO0)** via `ext1`, `ANY_LOW` |
| Second key as a wake source | — | **No.** GPIO35 (R2 kit's `ButtonAux`, the "IO" key) is outside the S3's RTC-GPIO range and cannot wake; on R8 that pad is a PSRAM data line and the LED/second key moves to GPIO46, also not RTC-capable |

The asymmetry is the whole point of this record. On the T-Deck, "off" is a
physical act and firmware's only power job is to spend the battery well while
the device is on (ADR-0014). On the Heltec, the same physical act exists — but
so does a second, narrower state that only firmware can enter, and that state
has hardware consequences of its own.

### The EC190708, and what firmware cannot do

The Heltec's power button is wired to an EC190708 one-button load switch
rather than to a mechanical latch. A press-and-hold of roughly three seconds
makes the part cut its output in hardware. That press is the switch's, not the
firmware's: the button firmware reads is the separate USER button on GPIO0,
which the board table already claims as `ButtonUser`
(`firmware-core/src/board.rs:1626-1628`) — and that is the button D5 gives both
the sleep gesture and the wake.

Firmware has **no input** to that part. There is no enable line, no I²C
register, no GPIO the ESP32-S3 can assert to make the switch cut power
itself. Any firmware action that calls itself "power off" is therefore a
description of the *effect it hopes for*, not of the mechanism available to
it. This ADR's naming rule (D6) exists because that gap is exactly where a
misleading label gets written.

**Uncertain, and recorded as such rather than smoothed over:**

- the EC190708's **quiescent on-current** — the datasheet's on-state figure of
  1.5 mA `[DATASHEET — EC190708 datasheet on-state current, quoted with no
  stated test condition; exact as a spec, but not a measurement of this board
  and not reproducible from the document alone]` — has no test condition, so
  it cannot be turned into a prediction for this carrier;
- the latch **OUT polarity** — which output state is "on" — is not established
  from the documents available here;
- the only published **carrier schematic is V0.7**, and the board under
  discussion is a V4 with the touch kit, so a schematic-derived claim is a
  claim about the closest available drawing, not about the unit in hand.

None of the three changes the decisions below; each of them bounds how
confidently a number may be stated, which is why D6's band is wide and its
fault threshold is a *classification* rather than a measurement.

### What firmware can actually reach

Given that the load switch cannot be commanded, the software-reachable minimum
is ESP32-S3 **deep sleep** with every rail the firmware controls turned off.
That is a hardware capability of this SoC and this carrier, not a preference:
the rails exist, the pins that gate them are in the board table, and the wake
path (an RTC-capable GPIO and `ext1`) exists. What it is *not* is the same
thing as the hardware cut, and the differences are the subject of D1, D5 and
D6.

### The pin facts this depends on

Every pin named below is already a claim in the board tables, so this ADR
names roles rather than inventing numbers:

| Fact | Where it is recorded |
|---|---|
| Radio DIO1 is **GPIO14** on every Heltec variant | `firmware-core/src/board.rs:1600-1603` (and `:1750`, `:2034`, `:2178` for the other three variants) |
| FEM LDO enable is **GPIO7** | `firmware-core/src/board.rs:1605-1607` |
| FEM CSD is **GPIO2** | `firmware-core/src/board.rs:1609-1612` |
| FEM CTX is **GPIO5** on KCT8103L; on GC1109 the same pad is `BoardReserved(5)` and CTX comes from the SX1262's DIO2 | `firmware-core/src/board.rs:1906` onward (the `FemGate` table, `Role::FemCtx` gated `Only(FemKind::Kct8103L)`) |
| GPIO46 is the revision-identify companion line, a `FemCps` strap on GC1109, and not a FEM line on KCT8103L (where it is the LED/second key) | `firmware-core/src/board.rs:1962`, `:2394-2400` |
| Vext enable is **GPIO36** on R2 and **GPIO40** on R8, and is **active LOW** | `firmware-core/src/board.rs:1614-1619`, `:2073-2077`, `:2217-2221` |
| USER button is **GPIO0**, claimed as `StrapInput` | `firmware-core/src/board.rs:1626-1628` |
| GPIO35 is the R2 kit's `ButtonAux` (and the bare board's `StatusLed`); on R8 it is `Reserved` PSRAM and the pair moves to GPIO46 | `firmware-core/src/board.rs:1630-1634`, `:1780-1783`, `:2343-2348` |
| The FEM's power-up sequence is CSD/companion LOW first, *then* the LDO | `firmware/src/heltec_probe.rs:451-476` (`identify_fem`'s steps 1–3) |
| `pm.rs` is SoC-level and has no board pins; light sleep stays disabled | `firmware/src/pm.rs:75-92`, and ADR-0016 §Context ("`pm.rs` … has no board pins at all") |

Two consequences follow immediately, and both are load-bearing:

1. **DIO1 is RTC-capable here.** GPIO14 is inside the S3's RTC-GPIO range
   (GPIO0–21, the range ADR-0014 §D4 clause 5 itself names), so the clause's
   premise does not apply to this board.
2. **The board table decides the shutdown sequence's shape.** On a GC1109
   board firmware must not drive GPIO5 at all — the table says that pad has no
   firmware-visible role — so "pull CTX low" is a step the *radio* performs
   (DIO2) on that revision and the *firmware* performs (GPIO5) on the other.
   A shutdown path that drives GPIO5 unconditionally would violate an
   invariant ADR-0016 §D1 built the table to enforce.

## Decision

### D1 — Deep sleep is the software "off" state, not an idle power-saver

**Decision.** On the Heltec, deep sleep is the state a user means when they
ask the device to stop. It is entered deliberately, it ends availability on
purpose, and it is never entered by a timer, a policy, or an idle heuristic.

**Not implemented (see §Status update).** No board enters this state today:
the shipped "off" is the PWR hold. This is the specification of the tier as it
would be built if the option were taken up, not a description of current
behaviour.

**Why that framing rather than "a very low power mode".** Deep sleep drops
continuous RX and the SX1262 entirely: the radio's supply is on Vext, and Vext
off means the receiver is gone — including the SX1262's own continuous-RX draw
of 4.6–5.5 mA `[DATASHEET — SX1262 datasheet continuous-RX current, cited the
same way ADR-0014 §D5 row 4 cites it]`, which is the floor any
availability-preserving design is stuck with. A device in this state is not a
slower node or a quieter node; it is **not a node**. Calling that an
optimisation would be a category error.

**This mirrors ADR-0014's reasoning and reverses its conclusion.** ADR-0014's
implicit question was "does this change the device's contract with the mesh?"
and its answer for deep sleep was yes, therefore out. This ADR asks the same
question, gets the same answer, and concludes that a state which is *entered by
the user* and *ends the contract on purpose* is not a violation of the
contract — it is the user exercising it. What 0014 correctly forbids is a
deep-sleep path that runs **without** the user asking: one that turns a node
into a hole in the mesh behind the operator's back. D8 restates that boundary
for the two tiers; D1 is the half that says the deliberate version is allowed.

**Consequences of taking it seriously, stated up front:** every invariant in
ADR-0014 §D1 (P1–P4) is suspended while asleep, not satisfied. There is no GPS
(P1), no UI (P2), no notification (P3) and no radio (P4) in this state. That is
not a licence to weaken those invariants while awake — the same posture
ADR-0014 §D1 already takes — it is the reason the state must be reachable only
by an act the user performed, and never by a timeout.

**Rejected alternative, recorded inline:** "make deep sleep a low-power idle
mode with a periodic RTC timer wake so the node re-attaches every few
minutes." Rejected because it is radio duty-cycling with extra steps: ADR-0014
§D5 row 4 excludes windowing RX on P4's "no dropped or missed RX", and a node
that is absent for most of a duty cycle is that exclusion with a worse
diagnostic story (peers see an unreachable node, not a slow one). It would
also put the device in a reboot loop by design, paying a cold boot per cycle.

### D2 — ADR-0014's exclusion does not carry over, and here is exactly why

**Decision.** ADR-0014 §D4 clause 5's "deep sleep is permanently out" is
**superseded for boards whose radio DIO1 is an RTC-capable GPIO**. The T-Deck
Plus is not such a board; the Heltec V4 is. Everything else in ADR-0014 stands
unchanged, including the light-sleep contract (§D4 clauses 1–4) and the rest
of §D5.

**Inert while unbuilt (see §Status update).** With no software sleep on either
board, ADR-0014's clause still describes both boards' shipped behaviour; this
section records that the clause's premise is board-specific, not that the
Heltec now has the state.

**The clause has three parts, and only one of them is general.** Reading it as
written (`docs/adr/0014-power-policy.md:192-200`):

| Part | Statement | Status on the Heltec |
|---|---|---|
| (a) | GPIO45 is outside the S3's RTC-GPIO range, so DIO1 cannot be an `EXT0`/`EXT1` wake source | **False.** DIO1 is GPIO14, inside GPIO0–21 |
| (b) | Deep sleep destroys volatile SPI2/UART state on wake, requiring a full radio re-init, which is "structurally incompatible" with P4's continuous-RX invariant | **True** — and irrelevant to the decision, see below |
| (c) | Therefore permanently out, and no future campaign should re-open it without a board revision | **Does not follow** from (a) on this board |

Part (b) is the one worth spending a paragraph on, because deleting it would
be the easy way to reconcile the two records and the wrong one. (b) is true
everywhere: a woken device is not the node that went to sleep, and the radio
must be re-initialised from scratch. What (b) actually argues is that deep
sleep cannot be an *availability-preserving* state. D1 accepts exactly that
and builds the whole design around it: the state is user-invoked, it is named
honestly (D6), and it is kept away from every automatic trigger (D8). (b) is a
constraint on *how* this state may be used, not evidence that it may not
exist.

**ADR-0014 already scoped the clause to its own board** — it says the
exclusion is "tied to this board's pin assignment, not an implementation gap"
(`docs/adr/0014-power-policy.md:199-200`). This ADR therefore does not overturn
that text; it makes its scoping visible, because a reader of ADR-0014 alone has
no way to know another board exists and would read the clause as a statement
about the project rather than about the T-Deck.

**How the reconciliation is recorded, mechanically:**

- ADR-0014 §D4 clause 5 gains a **single scoped note** pointing here, stating
  that (a) is the clause's premise, that the Heltec's GPIO14 does not meet it,
  that (b) survives as a constraint on use rather than a prohibition, and that
  §D5 row 2 and the §Out of scope bullet are read as scoped the same way. The
  note is an insertion; no other sentence of ADR-0014 changes.
- No other text of ADR-0014 is edited: not §D4's light-sleep contract, not §D5
  rows 1 or 3–9, not §D7/§D8. The campaign's own records stay as landed.
- This ADR states the supersession in its header as well, so the relationship
  is discoverable from either direction rather than only from the edited file.

**Rejected alternative:** leaving ADR-0014 untouched and writing a new record
that contradicts it. Rejected because two ADRs in the same directory would
then disagree about the same question with no mechanism saying which wins —
the exact failure mode a supersession field exists to prevent. A silent
contradiction is worse than either an amendment or a supersession, and an
amendment with a stated scope is cheaper than a supersession with a rewritten
clause.

### D3 — Power-down ordering is a safety invariant, not a preference

**Decision.** The rails and control lines are shut down in this order, and the
order is part of the contract, not an implementation detail a later leg may
rearrange:

| # | Step | Role / pin | Why it must be at this position |
|---|---|---|---|
| 1 | Save durable state | — | The PWR cut is not interceptable (D5), so the software path is not the only way out; it must flush while it still can, and everything else must already have been durable |
| 2 | Backlight to 0 | `LcdBacklight` | The screen must go black while its rail is still up, so the panel blacks out cleanly instead of fading through an unpowered flicker |
| 3 | Panel `DISPOFF`/`SLPIN` | panel controller | A controlled panel sleep costs nothing and leaves the panel in a defined state; it also removes any chance of a partial frame being latched |
| 4 | Stop the radio | SX1262 over SPI2 — standby, then sleep; wait out `BUSY` | **Vfem is not Vext.** The FEM's PA rail comes from the FEM LDO (GPIO7), not from Vext, so cutting Vext does not guarantee the PA's control lines and bias are quiet. The radio must be idle before any rail it or its front end depends on moves |
| 5 | CTX low | `FemCtx` — **GPIO5 on KCT8103L only**; on GC1109 step 4 already took DIO2 low and GPIO5 is `BoardReserved` | Driving the PA's TX path low before the FEM loses its supply is the whole point of the invariant |
| 6 | CSD low | `FemCsd` — **GPIO2** | CSD is the FEM's chip-select/data enable; leaving it driven high into an unpowered part is the back-power path (below) |
| 7 | FEM LDO off | `FemLdo` — **GPIO7** | Only now is the FEM's own rail allowed to drop, after both of its control inputs are de-asserted |
| 8 | Vext off | `VextEn` — GPIO36 (R2) / GPIO40 (R8), driven **HIGH** = disabled | Vext carries the panel, touch, GNSS and radio rails. It goes last because everything above still needs its supply to perform its own orderly stop |
| 9 | Apply holds, enter deep sleep | D4 | Holds are only meaningful once the pins are in their final levels |

**The invariant, stated once:** **CTX low → CSD low → LDO off — never the
reverse.** It is the power-up order applied backwards; `identify_fem`
(`firmware/src/heltec_probe.rs:451-476`) is the existing proof of the forward
direction, driving CSD (and GPIO46) LOW *before* the LDO comes up, and
`enable_vext` (`firmware/src/heltec_probe.rs:540`) applies the same discipline
to a rail one level up, floating every Vext load pin before the rail is
enabled. A shutdown path that does not mirror those two functions is wrong,
whatever it measures. No sleep path exists (§Status update); the one place the
order runs today is the radio's TX exit path, which stops the radio (step 4)
before dropping CTX (step 5).

**The damaging inversion, spelled out because "wrong order" sounds cosmetic
and is not.** Take the LDO down first, while CSD and CTX are still driven high:

- the FEM's control inputs sit at 3.3 V against a falling VDD, so the input
  clamp/ESD diodes inside the part forward-bias and **back-power the FEM
  through the ESP32's output drivers** — current flows out of two GPIOs into a
  rail the firmware believes is off, and the part is powered in an undefined
  sequence for as long as the pins stay high (which, in deep sleep, is the
  whole sleep);
- the PA's bias is left **enabled with no supply**: CTX selects the TX path,
  and a biased PA with an absent rail is an undefined operating point, not a
  quieter one — this is the class of mistake that produces a part which "still
  works" on the bench and degrades afterwards;
- the same back-power path is one of the two causes D6 names for a sleep
  current above 1 mA `[ESTIMATE — D6's fault threshold, derived from the
  expected band; a leakage path of this kind is order milliamps, not order
  microamps]`, so the mistake is at least *observable* on the bench — but only
  by someone who reads the number as a fault rather than as "a bit high".

**Two things this ordering does not do, recorded so they are not assumed:**
it does not protect against a rail the firmware does not control (the
EC190708's own outputs, the charger), and it does not make the sequence safe
to run twice. Step 4 is the only step whose precondition is a live bus; a
re-entry after step 6 has no radio to talk to and must not be attempted.

**Rejected alternative:** "stop the radio last, after the rails, since it will
be unpowered anyway." Rejected twice over — an SX1262 in RX when its supply
drops can leave the SPI2 bus mid-transaction with a driver enabled, and, more
importantly, the FEM's CTX state on the GC1109 revision *is* the radio's DIO2,
so "stop the radio" is not an independent step to be deferred there; it is the
only thing that de-asserts CTX.

### D4 — Hold only what would float to an asserting level, and never hold GPIO0

**Decision.** A pad is held across deep sleep **only if leaving it floating
could let the surrounding network pull it to an *asserting* level**. Every pad
that passes the test is held; every pad that fails it is not. Holding
everything is not a safe default: holds cost leakage, and one of them costs
the only wake path. Nothing is held today because no shutdown path exists
(§Status update); this is the hold set a future implementation must use, not
a description of landed code.

On this board "would float high" and "would float asserting" are the same
set: every control that matters asserts **high** (CSD, CTX, the FEM LDO's
enable), and the one active-LOW control — `VextEn` — must be held **high** to
stay de-asserted. The rule is about the *asserting* state, so a future control
that asserts low is a new row in this table, not an exception to it.

| Role | Pin | Level held | Why |
|---|---|---|---|
| `FemCsd` | GPIO2 | **low** | CSD high into an unpowered FEM is D3's back-power path; its float level is a guess, and a guess is not a shutdown |
| `FemCtx` | GPIO5 (KCT8103L only) | **low** | Same path, one line closer to the PA. On GC1109 this pad is `Reserved` and must not be driven at all — there is nothing to hold |
| `FemLdo` | GPIO7 | **low** | A regulator enable that floats is a rail that may come back up |
| `VextEn` | GPIO36 (R2) / GPIO40 (R8) | **high** (de-asserted — this line is active LOW) | The worst float on the board: a floating active-low enable risks re-powering the panel, touch controller, GNSS and radio during sleep |
| `ButtonUser` | GPIO0 | **never held** — configured in the RTC domain for `ext1` instead | See below; this is the one pad where a hold is a functional failure |
| `StatusLed` / `ButtonAux` | GPIO35 (R2) / GPIO46 (R8) | not held | Not RTC-capable, not an asserting control, and on R8 GPIO35 is a PSRAM data line the table marks `Reserved` |
| Everything else | — | not held | Left at its reset state; there is nothing on the board it can assert |

**Why GPIO0 must never be held — two independent reasons, either one fatal:**

1. **It stops being a wake source.** A held pad is held in the *digital* IO
   mux; `ext1` is armed in the **RTC** domain. A `gpio_hold_en` on GPIO0
   blocks that pad from being routed to the RTC domain, so the wake signal
   never arrives and the device is un-wakeable — by its software action, by
   its only button, by anything short of the PWR cut.
2. **It is a boot strap.** GPIO0 is claimed as `StrapInput` precisely because
   the ROM samples it at reset; a pad held low across the wake is a strap held
   low at the reset that follows. The consequence is a boot-mode question this
   ADR does not answer (see §Open questions) — which is itself a reason not to
   create the condition.

**The mechanism, in order, because the order is the invariant.** On the way
down: drive each pad to its table level as an output, `gpio_hold_en(pin)` per
pad, then `gpio_deep_sleep_hold_en()` — the global latch that keeps the
per-pad holds applied *through* deep sleep — and only then
`esp_deep_sleep_start()`. GPIO0 is never in that set; instead it is
configured through the RTC GPIO API (`rtc_gpio_init`, input enable, and the
pull direction its network needs) and the wake is armed with
`esp_sleep_enable_ext1_wakeup(1 << 0, ESP_EXT1_WAKEUP_ANY_LOW)`.

On the way up, the holds are **still applied** when the application starts.
The wake path must, before it touches the FEM, Vext or any held pin:

1. **re-drive every held pad to its de-asserted level as an output** — low for
   CSD/CTX/LDO, high for the active-low `VextEn`;
2. **then release the holds** — `gpio_deep_sleep_hold_dis()`, then
   `gpio_hold_dis(pin)` per pad;
3. **then `rtc_gpio_deinit`** for GPIO0 (and the RTC pull configuration) to
   hand the pad back to the digital mux.

Releasing first would return the pads to their reset state — input, floating —
for the duration of the release loop plus the time it takes to construct the
output drivers. Any external pull-up on CSD or CTX then asserts them into a
FEM whose LDO is *still off*: D3's inversion, for milliseconds, on **every**
wake. `rtc_gpio_deinit` comes last for the mirror reason: it takes GPIO0 out
of the RTC domain, and doing that before the pad is back under digital control
widens the window in which the one pin that must not float is floating.

**Rejected alternative:** "hold every pad; belt and braces." Rejected on three
counts — the leakage from held outputs is exactly the kind of term D6's
threshold would misattribute; a held rail-enable can fight the carrier's own
bias network; and on GPIO0 it silently destroys the feature, which is the
worst kind of failure to ship because it only shows up in the field.

### D5 — User-visible behaviour: entry, indication, wake, and the true-zero hint

**Not implemented (see §Status update).** There is no sleep gesture, menu row
or indication in the shipped firmware; the entry, indication, wake and
state-save behaviour below is the specification for the option.

**Entry — two of them, both deliberate:**

- **Long-press USER (GPIO0) for ~3–4 s**, with a **post-boot guard**. The
  guard exists because the same button is the wake source: a user who holds it
  through the boot would otherwise trigger a second sleep before the first
  frame; a stuck button would do the same without a user. The guard interval
  and the long-press threshold are the implementing leg's constants, pinned by
  a host test in `firmware-core` (ADR-0014 §D3.2's rule that pure logic lives
  where `cargo test` runs).
- **An admin-menu action**, alongside the existing `MenuAction` rows
  (`firmware/src/ui/screens/admin_menu.rs`) — the discoverable path for a user
  who is looking for "off" rather than pressing buttons.

**Sequence, as the user experiences it:** a brief on-screen indication, the
backlight off, the screen black, then D3's rail sequence, then sleep. The
indication's wording is D6's decision ("Sleeping…", not "Shutting down") and
its duration is the leg's to choose, bounded below by one visible frame and
the backlight's own write. The point of showing anything at all is that the
alternative is a screen that goes black with no explanation while the device
is still awake for another few hundred milliseconds.

**Wake is a cold boot, and must be treated as one.** Deep sleep on this SoC
is a reset, not a resume: the application starts from the top, RAM contents
are gone, and the only evidence of what happened is
`esp_sleep_get_wakeup_cause()`. The design therefore:

- compares the cause against `ESP_SLEEP_WAKEUP_EXT1` and, on a match, **skips
  the boot splash** — the splash (`ActiveScreen::Splash`,
  `firmware/src/ui/mod.rs:1437`; dismissal at `:3833`) is an animation for a
  power-on, and a device coming back from a deliberate sleep should reach the
  screen the user left it on, not a second boot;
- restores the same state any other cold boot restores, from NVS. There is no
  "resume path" to write, and no attempt is made to freeze a running UI.
  Anything that is not in a store when the user presses the sleep action —
  or later presses PWR — is lost, and that is the design, not a gap.

**Surface the true-zero hint where the question is actually asked.** Both
entry paths carry one line: **"Hold PWR 3 s for off"**. The admin row shows it
as its subtitle; the sleep indication shows it as its second line, because a
user who wants the device *actually* off is standing in front of it at exactly
that moment. A hint in a manual answers a question nobody asks there.

**State must be saved proactively, and this is a consequence of the hardware,
not a policy choice.** The EC190708 cuts power with no notification to the
SoC: no interrupt, no last-gasp hook, no wake cause to inspect afterwards —
because there is nothing to wake. A design that assumed a shutdown handler
would lose the newest user-visible state every time someone took the path this
document recommends for true zero. The obligation that follows is concrete: at
the moment a user could plausibly press PWR, everything they would notice
losing must already be durable. Auditing which stores are write-through and
which are deferred is the implementing leg's work; the acceptance criterion is
"a message composed thirty seconds before the PWR hold is still there".

**Rejected alternative:** "make long-press USER the only entry; the menu row
is redundant." Rejected because a long-press with no visible affordance is
undiscoverable, and the admin menu is where the project already puts the
settings a user goes looking for. The two are not competing implementations of
one action; they are the discoverable and the habitual path to the same one.

### D6 — Name it honestly: sleep is not off, and the label must say which

**Decision.** The software state is called **Sleep**. The word **Off** is
reserved for the hardware cut. No string, menu row, doc page or log line may
describe the software state as "off", "power off" or "shut down". No
software-state string is shipped, because the state is not built (§Status
update); if it is, this naming contract applies unchanged.

| Concept | Wording | Where it appears |
|---|---|---|
| Software state | **Sleep** | admin-menu row label; wake-cause log line; this ADR |
| Its cost | "~100–250 µA `[ESTIMATE — D6's expected band; basis stated in the table below]`; the PWR hold is the only true zero" | the row's subtitle/help text |
| The hardware cut | **Off** — "Hold PWR 3 s" | the sleep indication's second line; docs |
| The transition | "Sleeping…" | on-screen indication at entry |

**Why this is not pedantry.** The software state delivers microamps; the
hardware cut delivers nothing. A user told "off" will put the device in a bag
for a month and expect the battery to be where they left it. At the band's
upper bound, a month of sleep is 250 µA × 720 h ≈ 180 mAh `[ESTIMATE — the
range's upper bound times 30 days, not a measurement; on a 3 Ah-class pack
that is a few percent, which is exactly the kind of "a few percent" a label is
supposed to keep the user from having to discover]`. That is small enough that
the honest label costs almost nothing, and large enough that a dishonest one
is a support ticket.

**Expected range and what a reading means.** The numbers below are D2-tagged
estimates with their basis stated, because no measurement path exists in this
project (ADR-0014 §D2) and this ADR does not reopen that ruling (§D5 row 6).

| Reading | Classification | Basis |
|---|---|---|
| `~100–250 µA` | **expected** for a healthy board | `[ESTIMATE — datasheet-order sum: SoC deep-sleep current (single-digit µA with the RTC running), the 8 MB octal PSRAM's standby draw, the D4 hold leakage, and the EC190708's own quiescent current. The last term is the unbounded one: if the datasheet's untested 1.5 mA were real the device would sit outside this band entirely, which is why the band is stated as conditional on that term being small]` |
| `≤ ~100 µA` | plausible, better than expected | `[ESTIMATE — the band's lower edge; a plausible outcome if the EC190708's real quiescent current is a few microamps rather than the datasheet-order worst case]` |
| `>1 mA` | **fault, not variance** | `[ESTIMATE — order-of-magnitude threshold: every term in the expected sum is microamp-class except the EC190708's quiescent current, so a milliamp reading means either that part is at its worst-case datasheet order or a rail is leaking through D3/D4's inversion path]` |
| tens of mA | **not asleep** | the sequence did not complete (radio still in RX, backlight on, or the entry aborted) |

The fault row is deliberately a *classification* with two named causes rather
than a tolerance band. "A reading above 1 mA `[ESTIMATE — D6's fault
threshold from the table above]` is one of two specific faults" is a bench
instruction someone can act on without re-deriving D3 and D4.

**Rejected alternative:** "label it 'Power off' and let the microamps be a
detail." Rejected: the detail is the difference between the state the product
can deliver and the state the words promise, and the user's mental model is
the only thing the label exists to shape. The reverse error — calling the PWR
cut "deep sleep" — is worse still, because it would make the hardware path
look like something firmware could automate.

### D7 — A board capability, following ADR-0016 §D6's precedent

**Decision.** Deep sleep is a **board capability**, declared as data on the
board profile and compiled in only for boards that declare it — the same shape
ADR-0016 §D6 chose for text entry, and for the same reasons. **Not built (see
§Status update):** `BoardProfile` has no `sleep` field today and the enum below
is design, not code; the capability-completeness check lands with an
implementation.

```rust
/// Whether this board has a firmware-reachable low-power state, and what
/// wakes it. A property of the fitted hardware, never a runtime preference.
pub enum SleepCapability {
    /// No software sleep action exists on this board.
    None,
    /// User-invoked deep sleep with every controllable rail off, woken by
    /// the USER button through `ext1` on an RTC-capable GPIO.
    DeepSleepWakesOnUserButton,
}

pub struct BoardProfile {
    // ...
    pub sleep: SleepCapability,
}
```

`T_DECK_PLUS_PROFILE` declares `SleepCapability::None`;
`HELTEC_V4_R2_PROFILE` and `HELTEC_V4_R8_PROFILE` declare
`DeepSleepWakesOnUserButton`. The Vext pin difference between R2 and R8 is
*not* in this enum — it is in the pin table, where the board's claims already
live, exactly as ADR-0016 §D2 keeps a pin fact out of a board identifier.

**What the T-Deck build does: nothing.** No menu row, no long-press handler,
no hold call, no wake-cause branch, no rail sequencing, no `sdkconfig`
change. Because the capability is a compile-time value, the T-Deck binary
contains none of the code, so "no T-Deck behaviour changes" is a property of
the binary rather than of a runtime branch — ADR-0016 §D6's argument,
applied verbatim, and the reason ADR-0016 §D4's golden-framebuffer gate stays
meaningful without modification.

**Validation is host-testable, and should be.** ADR-0016 §D1's
capability-completeness check extends here: a profile declaring
`DeepSleepWakesOnUserButton` implies the table claims an RTC-capable pin as
the wake input (GPIO0, claimed `StrapInput`), and implies that pin is *not*
claimed as an output anywhere. Both are checkable from the tables alone, on
the host, with no hardware — which is the only kind of evidence this project
can run in CI for either board.

**Why it is not a `BoardVariant` axis.** It does not vary independently of the
board: there is no T-Deck configuration with it and no Heltec configuration
without it. As an axis it would enumerate combinations that cannot exist,
which is ADR-0016 §D2's matrix-honesty argument for keeping text entry a
profile field. The memory and panel axes do not change it either; only the
pins it drives, and those are already table data.

**Rejected alternative:** a `#[cfg(board = "heltec")]` in the shutdown path
and in the menu. Rejected for ADR-0016 §A4's reason — a `#[cfg]` in a driver
is unreviewable as a whole because there is no table to read and no way to
enumerate which combinations are reachable — with the additional hazard that
the damaging decisions here are made *before* boot completes, where a
mis-set feature is invisible until a rail is already inverted.

### D8 — Two tiers, and the 30 s screen timer stays where it is

**Decision.** There are two distinct low-power tiers and they are not to be
collapsed. **Tier 2 is not built (see §Status update),** so tier 1 is the whole
shipped low-power story; the separation below is the rule if the second tier
is ever scheduled.

| | Tier 1 — screen off | Tier 2 — deep sleep |
|---|---|---|
| Trigger | `screen_sleep_timeout_s`, default 30 s (`RuntimeSettings`) | a user action only (D5) |
| Mechanism | backlight off + panel `SLPIN` + the slowed asleep tick (`firmware-core/src/ui/idle_tick.rs`, `ASLEEP_IDLE_TICK_MS` at `:170`) | all rails off, SoC in deep sleep (D3/D4) |
| Radio | receiving; the node is present | unpowered; the node is absent |
| Notifications | still rendered (the blink at the asleep tick) | impossible |
| Wake | any touch/key/trackball, ~one frame + panel wake | the USER button, one cold boot |
| Availability contract | unchanged — ADR-0014 §D1's P1–P4 still hold | deliberately suspended (D1) |

**The existing 30 s timer is not the deep-sleep trigger, and must not become
one.** It is a statement about *attention* — the screen is unread while nobody
is looking — not about *availability*. A node's job includes the hours nobody
is touching it: it receives, it relays, it notifies. Reusing the idle timer
would mean every device silently leaves the mesh 30 seconds after its owner
stops poking it, which is precisely the failure ADR-0014 §D1's P4 exists to
prevent, arrived at from the "power" direction instead of the "radio" one.
Two further reasons it cannot be reused:

- **A notification is rendered, not merely posted.** ADR-0014 §D7's blink is
  produced by `ui_task` at the tick period; a device in deep sleep has no tick
  and no radio, so P3 would be suspended by an idle timer — a guarantee the
  user never agreed to suspend.
- **The settings are different questions.** `screen_sleep_timeout_s == 0` is
  the existing "never sleep the screen" sentinel
  (`firmware-core/src/ui/idle_tick.rs:52-55`). Binding deep sleep to that
  timer would silently convert "keep the screen on while I read" into "keep
  the radio on", or the reverse, depending on which way the sentinel were
  interpreted. Two states, two triggers, two settings.

**The cost of the second tier is real and is the reason for the first.** A
screen-off wake is bounded by the panel's mandatory `SLPOUT` settling plus one
repaint — ADR-0014 §D7 records the ~200 ms figure for that path. A deep-sleep
wake is a full boot plus an NVS restore: the splash-skip in D5 is an
acknowledgement of that cost, not a removal of it. That asymmetry is the whole
reason the device should return to tier 1 on its own and reach tier 2 only
when asked.

**Rejected alternative:** "deep sleep after N minutes of screen sleep, and
wake on the RTC timer to re-attach." Rejected for D1's reasons plus this one:
a timer-woken node is not asleep and not awake — it is a node whose
availability is a fraction, undocumented and unmeasurable, which is worse for
every peer than either endpoint.

## What could not be determined without a schematic or a multimeter

Recorded so that no claim above is read as more certain than it is. Each item
names the decision it bounds; none of them reverses a decision, because every
decision here is designed to survive the unknown being unfavourable.

| # | Unknown | Why it matters | How it would be closed |
|---|---|---|---|
| 1 | **EC190708 quiescent on-current** — the datasheet's untested on-state figure has no test condition | Sets the sleep floor and therefore whether D6's expected band or its fault row is the realistic one | a current reading across a battery-only supply with the device asleep |
| 2 | **EC190708 latch OUT polarity** — which output state is "on", and whether the part's state survives a battery reconnect | Decides whether the rail can be on before the SoC ever runs, and how to describe the PWR press | a schematic revision later than V0.7, or a scope on the OUT pin |
| 3 | **Carrier supply path and charging** — what USB feeds, and what happens with USB and battery both present | Bounds D6's "on USB there is no off" claim precisely (the claim as written is the established behaviour: PWR gates the battery only) | carrier schematic |
| 4 | **Whether the status LED is populated under the kit** — GPIO35 is `StatusLed` on the bare R2 table and `ButtonAux` on the R2 TFT-kit table | A loaded LED on a driven pad is a leakage path in sleep; an unpopulated one makes the `StatusLed` role a claim about a pad rather than a lamp | visual inspection of a kit unit |
| 5 | **GPIO35's external pull-up** — its float level when released | Decides whether it can assert anything at all, which is why D4 does not hold it; if it floated high into an always-powered LED it would be a leakage term | a multimeter on the released pad |
| 6 | **`VextEn`'s external bias** — pull-up or pull-down, and of what value | D4 holds this pad high for a *reason*; if the carrier already pulls it high the hold is belt-and-braces, and if it pulls it low the hold is the only thing keeping the rail off | schematic or a meter across the enable |
| 7 | **GPIO0's button network** — the pull direction and whether the RTC-domain pull is required | Confirms `ANY_LOW` is the right `ext1` level and that `rtc_gpio_init`'s pull configuration matches the hardware | a meter on the pad, pressed and released |

## Open questions

This ADR deliberately does not settle these; each is a product or hardware
question, not a design preference, and each must be recorded by whoever
depends on it rather than inferred from this document.

1. **Should the T-Deck ever offer a software sleep?** Out of scope here, and
   answered *neither* way by this ADR. ADR-0014 §D4 clause 5's premise (DIO1 is
   GPIO45, not RTC-capable) rules out a *radio* wake on that board, but not a
   button wake: the trackball's five pins are all inside the RTC range, so a
   user-button-style sleep is physically possible there too. The T-Deck also
   already has a physical latch, so the product argument is different rather
   than absent. The point of listing it is that ADR-0014 must not be left
   silently ambiguous: its clause is now scoped (D2), and the T-Deck's own
   question is *open*, not answered by implication.
2. **Does a wake with the button still held re-sample the GPIO0 strap and
   enter ROM download mode instead of the application?** GPIO0 is a boot strap
   (`StrapInput`), and the wake path is a reset, so the question is real and
   not answerable from the documents here. It matters to D5's post-boot guard
   (which assumes the app does boot) and to D4's "never hold GPIO0" rule (a
   held strap and a pressed strap are the same electrical condition at the
   sampling instant). If the answer is "yes, sometimes", the guard is
   insufficient and the long-press gesture needs a different shape.
3. **How much of the state-save audit (D5) is already satisfied?** Which
   stores are write-through and which buffer before writing is a property of
   the stores, not of this decision. The criterion is stated; the audit is the
   implementing leg's, and until it exists "the state is not saved by the
   hardware cut" is a known risk rather than a closed item.

## Consequences

- **The hardware cut takes no prisoners.** Pressing PWR for three seconds
  removes power with no notification, so nothing can be flushed on the way
  out. The only defence is that everything durable is already durable — a
  property of the stores, audited once and then defended by review, not by a
  shutdown hook that only the software path would ever run.
- **Waking costs a cold boot.** Splash-skip and NVS restore make it
  tolerable; they do not make it a resume. Every subsystem that boots must
  keep booting correctly from a wake, including the ones that assume "first
  boot of the session" means something.
- **A sleeping device is not reachable on the mesh.** It cannot receive, relay
  or acknowledge anything, and no peer-side mechanism exists to say "this node
  is off rather than out of range". For a device whose value is partly being
  a node, that is the price of the state, and it is why D8 keeps the state out
  of every automatic path.
- **A wrong hold can make the device un-wakeable by its own button.** D4's
  rule is what prevents it; the escape hatch when it happens is the same PWR
  hold this ADR tells users about, which is at least the operation a stuck
  device already needs.
- **The shutdown path bypasses every driver's orderly teardown.** It stops a
  radio, drops rails and resets the SoC without running destructors or
  closing stores. Each store's durability therefore becomes a design
  constraint rather than an implementation detail, and each driver's
  "shutdown-safe" state must be expressible without its normal `Drop` path.
- **This is the first production code to touch the FEM rails.** As of this
  writing `firmware/src/heltec_probe.rs` is the only code that drives
  `FemLdo`/`FemCsd`/`FemCtx`; the production Heltec path does not yet. The
  ordering table in D3 is therefore both the shutdown contract and the first
  place the power-up path will be written against — the two must be reviewed
  against each other, or the forward and reverse directions will drift.
- **It is cheap to review now and expensive to retrofit.** No code changes
  today; the decisions are a table, a hold set, an ordering invariant and two
  enum values. Retrofitting the ordering after a shutdown path exists is how a
  "temporary" LDO-first sequence becomes permanent.

## Alternatives Considered

**A1 — No software sleep on the Heltec; the PWR hold is enough.** **Status
update (2026-11-29): this is the shipped position — see §Status update.** It
was rejected as a *complete* answer, for the narrower reason below rather than
"more power saving is better": the recorded design is the additive state a
future requirement could justify. The hardware cut
already delivers true zero, so software sleep cannot beat it on power; what it
adds is a state the hardware cannot express — *suspended, state restored, back
on one short button press*. Without it, "off for the afternoon" costs a full
PWR hold to leave and loses everything, and the only alternative is staying
awake as a receiving node at the DFS idle floor. The state is worth having
because it is different, not because it is lower.

**A2 — Timer-driven deep sleep with an RTC wake.** Rejected: it is radio
duty-cycling by another name (ADR-0014 §D5 row 4 excludes that on P4), it
makes node availability an undocumented fraction rather than a fact, and it
converts a user action into a background process nobody asked for. See D1 and
D8.

**A3 — Light sleep instead of deep sleep.** Rejected for this purpose: light
sleep is defined by keeping the radio, bus state and PSRAM alive, which is the
*opposite* goal — ADR-0014 §D4 specifies that contract so the node stays a
node, gated on a hardware validation path that does not exist yet. Deep sleep
is the only state that ends availability and drops the rails, which is what a
user asking for "off" wants. The two are not variants of one lever; they are
different products. `firmware/src/pm.rs` keeps `light_sleep_enable: false`
(`firmware/src/pm.rs:88`) unchanged: deep sleep is `esp_deep_sleep_start`, not
a PM mode.

**A4 — Hold every control pad for safety.** Rejected: the holds are a leakage
term D6's threshold would misattribute, a held active-low enable can fight the
carrier's bias network, and on GPIO0 a hold destroys the only wake path (D4).
"Hold what would assert" is a rule that can be reviewed; "hold everything" is
a habit that cannot.

**A5 — Assume a shutdown hook exists and save state on the way out.** Rejected
as a factual error: the EC190708 cut is not interceptable, so the hook would
never run on the path this ADR recommends for true zero. A design that
depended on it would lose the newest state exactly when the user took the
advice.

**A6 — Declare the capability with `#[cfg]` in the shutdown path and the
menu.** Rejected for ADR-0016 §A4's reasons (no table to read, no way to
enumerate reachable combinations, checks that happen at the wrong time), plus
the boot-phase hazard: these decisions are made before the runtime can be
trusted to notice a mistake.

## Out of scope

- Any code, `sdkconfig`, `firmware/src/pm.rs` or build-file change. This
  ADR is docs-only, and no implementing leg is scheduled (§Status update).
- The Heltec production bring-up path (FEM/Vext power-*up*). D3 states the
  forward and reverse directions are one contract, but only the down direction
  is decided here.
- Light sleep, and ADR-0014 §D4's contract for it — untouched.
- Whether the T-Deck gets a software sleep — §Open questions 1.
- Any change to `screen_sleep_timeout_s` or its 30 s default; ADR-0014 §D5
  row 7's product-decision exclusion is unchanged.
- Measurement of any number in this document; ADR-0014 §D5 row 6 is not
  reopened. D6's band is an estimate with its basis stated, per §D2.
- Charging, USB power-path behaviour, and anything the EC190708 does with the
  battery that the firmware cannot observe.
- The EC190708's own replacement or bypass. This ADR describes the part as
  fitted, not how it should have been wired.

## Sources

- `docs/adr/0014-power-policy.md` — §D2 (the estimate-labelling rule this
  document follows), §D3.2 (host-testable logic belongs in `firmware-core`),
  §D4 clause 5 (`:192-200`, the deep-sleep exclusion and its board-scoped
  premise), §D5 rows 2/4/6/7 (the not-attempted register this ADR narrows),
  §D7 (the screen-sleep tier, the ~200 ms wake figure), §D8 (DFS, and
  `light_sleep_enable: false`).
- `docs/adr/0016-board-abstraction.md` — §Context ("`pm.rs` … has no board pins
  at all"), §D1 (compile-time board facts, `validate`), §D2 (the four axes,
  and why a fifth per-board fact is a profile field not an axis), §D5
  (`Reserved` semantics), §D6 (the capability-driven-feature precedent this
  ADR follows in D7), §A4 (feature-flags-only rejected).
- `firmware-core/src/board.rs` — `HELTEC_V4_R2_BARE_CLAIMS` at `:1567`
  (`RadioDio1` GPIO14 `:1600-1603`; `FemLdo` GPIO7 `:1605-1607`; `FemCsd`
  GPIO2 `:1609-1612`; `VextEn` GPIO36 active-low `:1614-1619`; `ButtonUser`
  GPIO0 `StrapInput` `:1626-1628`; `StatusLed` GPIO35 `:1630-1634`),
  `ButtonAux` GPIO35 `:1780-1783`, `HELTEC_V4_R2_FEM_CLAIMS` at `:1906`
  (`FemCtx` GPIO5 gated `Only(FemKind::Kct8103L)`; GPIO5 `BoardReserved(5)` on
  GC1109), `HELTEC_V4_FEM_IDENTIFY_AUX_GPIO` GPIO46 `:1962`, the R8 tables'
  `VextEn` GPIO40 `:2073-2077` / `:2217-2221`, and GPIO46 as
  `StatusLed`/`ButtonAux` `:2343-2348` / `:2395-2400`.
- `firmware/src/heltec_probe.rs` — `identify_fem` at `:451-476` (CSD and
  companion LOW *before* the LDO, the forward direction D3 inverts) and
  `enable_vext` at `:540` (floating every Vext load pin before the rail
  comes up).
- `firmware/src/pm.rs` — module doc on DFS and why light sleep stays off;
  `:88`'s `light_sleep_enable: false`, unchanged by this ADR.
- `firmware-core/src/ui/idle_tick.rs` — the screen-off tier's pure logic:
  `DIM_LEAD_MS` `:25`, `ASLEEP_IDLE_TICK_MS` `:170`, and the
  `screen_sleep_timeout_s == 0` "never sleep" sentinel (`:52-55`).
- `firmware/src/ui/mod.rs` — `ActiveScreen::Splash` `:1437`, the boot splash's
  dismissal `:3833`, `sleep_screen`/`wake_screen` `:4451`/`:4405` (the tier-1
  transition D8 keeps separate from tier 2).
- `firmware/src/ui/screens/admin_menu.rs` — the `MenuAction` rows the
  admin-menu entry (D5) joins.
- `xtask/src/power_provenance.rs` — the mechanized form of ADR-0014 §D2 that
  every power figure in this document is written to satisfy.
