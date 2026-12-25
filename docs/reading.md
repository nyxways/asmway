# Making code faster with asmway

## Order

| Question | Command |
|---|---|
| Which function takes the time, and who calls it? | `profile` |
| Which function got slower? | `profile --save` of both, then `profile old.json new.json` |
| Where does a run miss the cache or mispredict? | `profile --counters` |
| What did my change do to the code? | `diff` |
| What does the loop look like now? | `show`, then `show --full` |
| Where does this value come from, and what holds the loop back? | `why` |
| Why did the compiler do that? | `diff` with remarks, then `passes` |
| Are the misses the problem? | `cache` |
| Is it faster? | `cycles` |

A hit of `--counters` lands some instructions after the one that missed (skid): trust it for a loop or a function, not for one line.

Build both sides with the same flags and with debug information. A finding is not a speed-up until `cycles` says so.

In `show`, the values that a loop carries bound its speed: a long chain from one turn to the next cannot run in parallel. Splitting it into independent chains is what `float-sum-lanes` does.

## Reading a finding

- "main loop" does the most work. "loop for the rest" handles what is left over; it matters for short inputs. "outside the loops" runs once.
- `(inferred)` is a pattern and may be wrong: check it with `show --full`.
- No findings can be right: other registers or other loop control is no difference (`same-loop-new-shape`, `cpp-quiet-span`). A check that was already before the loop costs nothing in it: a change to it is reported "outside the loops" (`bounds-check-already-hoisted`).
- Of a loop that holds other loops in both builds, the width, unrolling, shuffles and branches are not reported; look at the inner loops.

## Findings

`-` is what you usually want, except for vector width and unrolling. Case folders are in [`cases/`](../cases/README.md).

| Finding | Meaning | What removes or brings it | Case |
|---|---|---|---|
| bounds check | an index is compared with a length, and panics if out | iterate over the slice; index a fixed-size array with a type that fits it | `bounds-check-table` |
| slice range check | a range is compared with a length | cutting all slices to one length before the loop trades bounds checks for this, once | `bounds-check-in-remainder` |
| unwrap check | `unwrap` or `expect` can panic | handle the missing value, such as with `unwrap_or` | `unwrap-in-loop` |
| arithmetic check | overflow or division by zero can panic | a divisor the compiler knows is not zero; wrapping operations where wrapping is right | |
| allocation check, call to `grow_one` | the vector can grow in the loop | reserve before, or `collect` | `vec-growth` |
| call | the callee was not inlined, so the loop around it often cannot be unrolled or vectorized | remove `#[inline(never)]`, add `#[inline]` across crates | `call-inlined` |
| call to a function without a name | often a virtual or indirect call | a `final` class or a concrete type instead of `dyn` or a base class | `cpp-virtual-to-direct` |
| division | a slow instruction; counted as the most that one turn passes, so a 64-bit division written beside a 32-bit one for small numbers is 1 | a constant divisor becomes multiplies and shifts; an `assert!` that goes with it shows as "other check" | `division-by-constant` |
| float division | the same, for floats; it cannot be started again in every cycle | multiply by the reciprocal, where the last bit may differ | |
| spill loads or stores | more values live at once than registers | split the loop, or carry fewer values | `spill`, `c-loop-split` |
| store to a fixed address | memory is written in every turn | keep the value in a local and store it after the loop | `store-in-loop`, `c-store-to-local` |
| branch | a condition inside the loop picks what a turn does | compute both values and select one; a type with no separate tag, such as `Option<NonZeroU32>` | `c-branch-to-select`, `option-nonzero` |
| overlap test | the loops are there twice, and which one runs depends on whether the pointers overlap | `restrict` in C; in Rust, slices from `&mut` and `&` parameters | `c-restrict` |
| scalar conversions | elements of a vector loop are converted one by one | a conversion that needs no clamp or test, such as `to_int_unchecked` where the range is known | `float-to-byte-unchecked` |
| shuffles | elements are moved within or between vectors | keep each field in its own array, not an array of structs | `cpp-struct-of-arrays`, `float-to-byte-unchecked` |
| load from a fixed address | the same memory is read in every turn | read it into a local before the loop; do not clone an `Arc` in each turn | `c-load-out-of-loop`, `arc-clone-in-loop` |
| early exit | a branch leaves the middle of the loop, which stops vectorizing; counted as the most that one turn passes, so exits on two ways of which a turn takes one are 1, also when they are different tests; told for the main loop only, with those that leave it from a loop inside it | finish all elements and decide after the loop; sum in a wider type and test it once | `early-exit`, `c-early-exit-removed`, `checked-sum-widened` |
| vector width | bytes per instruction | remove checks, exits and calls; walk memory in order; a prefetch in the loop can stop it; for float sums, keep lanes yourself or allow the compiler to reorder the adds | `float-sum-lanes`, `early-exit`, `c-loop-interchange`, `c-prefetch-blocks-vectors`, `c-float-reassociate` |
| unrolled by n | copies of the body in one turn | often lost when the loop's end is harder to count: a `v != end` loop over an index loop | `c-end-pointer` |
| loops | the number of source loops | splitting a loop to lower register pressure shows as 1 -> 2 | `spill` |

## Changes that show no finding

| Change | What happens | Case |
|---|---|---|
| `restrict`, or two `&mut` that cannot overlap | overlap tests before the loops go away | `c-restrict` |

Compare `show --full` for these.

## When nothing changed

1. `diff --old-remarks a.txt --new-remarks b.txt` puts the compiler's words under each finding.
2. `passes --save` on the old source, `passes --old` on the new one: the first pass where they differ is where the change took effect or did not.

## Proving it

- `cycles old new`: run it on the input you care about. "no difference that can be told from noise" means the change is not shown to help; use `--runs` or a longer run.
- A program that calls the function once and briefly measures mostly its start: repeat the call inside the program.
- `cache` is a model without a prefetcher. It explains misses; it does not give time.
