-- The right fact for the wrong goal: both must reject it.
theorem mixed_up (a b : Int) (hlt : a < b) : a ≤ b := by
  exact hlt
