-- A loop inside a loop, by hand: `lap.in.s` and `lap.in.c` give the two
-- variables of the inside loop when it is over. `rename_i` names the
-- unnamed things of a case; `have` brings in a theorem proved above as a
-- fact. (omega goes through the `if`s that `unfold` shows by cases.)
def lap.in.s (s c : Int) : Int :=
  if c < 2 then
    lap.in.s (s + 1) (c + 1)
  else
    s
termination_by (2 - c).toNat
decreasing_by all_goals omega

def lap.in.c (s c : Int) : Int :=
  if c < 2 then
    lap.in.c (s + 1) (c + 1)
  else
    c
termination_by (2 - c).toNat
decreasing_by all_goals omega

def lap (n s r : Int) : Int :=
  if r < n then
    lap n (lap.in.s s 0) (r + 1)
  else
    s
termination_by (n - r).toNat
decreasing_by all_goals omega

theorem in_ends (s c : Int) (hc : c ≤ 2) : lap.in.s s c + c = s + lap.in.c s c ∧ lap.in.c s c = 2 := by
  fun_induction lap.in.s s c
  all_goals unfold lap.in.c
  all_goals omega

theorem lap_ge (n s r : Int) (hs : s ≥ 0) : lap n s r ≥ 0 := by
  fun_induction lap n s r
  · trace_state
    rename_i s r h ih
    trace_state
    have ends := in_ends s 0 (by omega)
    trace_state
    omega
  · omega
