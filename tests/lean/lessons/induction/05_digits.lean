-- Every number has at least one digit.
theorem digits_pos (n : Int) : digits n ≥ 1 := by
  fun_induction digits n
  · omega
  · omega
