-- Theorems about recursion.py. Each definition was accepted only after its
-- measure was shown to go down at every call (decreasing_by all_goals omega).

-- unfold opens one level: the recursive call stays in the goal.
theorem halvings_small (n : Int) (h : n ≤ 1) : halvings n = 0 := by
  unfold halvings
  trace_state
  split
  · rfl
  · omega

theorem digits_one_digit (n : Int) (h1 : 0 ≤ n) (h2 : n < 10) : digits n = 1 := by
  unfold digits
  split
  · rfl
  · omega

-- The same goal the measure check proves for count_by_sevens.
example (n : Int) (h : ¬n < 7) : (n - 7).toNat < n.toNat := by
  trace_state
  omega

#eval digits 2024
#eval digit_sum 2024
#eval halvings 1000
#eval count_by_sevens 50
