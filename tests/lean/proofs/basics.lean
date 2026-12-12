-- Each reduced-set tactic on its own, with the goal states shown.

theorem lt_gives_le_and_ne : ∀ (a b : Int), a < b → a ≤ b ∧ a ≠ b := by
  intro a b hab
  trace_state
  constructor
  trace_state
  · omega
  · omega

theorem by_hypothesis (a b : Int) (hle : a ≤ b) (hlt : a < b) : a ≤ b ∧ a < b := by
  constructor
  · exact hle
  · exact hlt

theorem arithmetic (a : Int) : 2 + 2 = 4 ∧ a = a := by
  constructor
  · rfl
  · rfl

theorem doubling (a : Int) (h : a > 3) : a * 2 > 5 := by
  omega

theorem odd_is_not_even (a : Int) (h : 2 * a = 1) : False := by
  omega
