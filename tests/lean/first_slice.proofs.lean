-- Theorems about the functions in first_slice.py. tools/lean_prove_diff.py
-- puts them after `p2w lean first_slice.py` and checks the file in real Lean
-- and in `p2w prove`: the verdicts and the output must match.

theorem clamp_between (x lo hi : Int) (h : lo ≤ hi) :
    lo ≤ clamp x lo hi ∧ clamp x lo hi ≤ hi := by
  unfold clamp
  trace_state
  split
  · omega
  · split
    trace_state
    · omega
    · omega

theorem sign_of_positive (n : Int) (h : n > 0) : sign n = 1 := by
  unfold sign
  split <;> omega

theorem max_is_upper (a b : Int) : max_of a b ≥ a ∧ max_of a b ≥ b := by
  unfold max_of
  split <;> omega

theorem logic_same (a : Int) : logic a a = 1 := by
  unfold logic
  split
  · rfl
  · omega

theorem leap_2024 : is_leap 2024 = 1 := by
  rfl

theorem floor_div_negative : floor_div 7 (-2) = -4 := by
  rfl

#eval clamp 5 0 3
#eval is_leap 1900
#eval floor_div (-7) 2
#eval floor_mod 7 (-2)
