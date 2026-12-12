-- A proof that stops early: both must reject it.
theorem half_done (a b : Int) (h : a < b) : a ≤ b ∧ a ≠ b := by
  constructor
  · omega
