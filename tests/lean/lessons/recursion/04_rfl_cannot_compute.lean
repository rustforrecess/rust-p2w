-- #eval runs fact. A proof can't: Lean won't compute a definition that
-- calls itself, so rfl fails even though fact 3 is 6.
#eval fact 3

theorem fact3 : fact 3 = 6 := by
  rfl
