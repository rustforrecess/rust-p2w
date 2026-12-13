-- Dividing by a negative number: Python's // rounds down; Lean's own `/`
-- keeps the remainder from going negative. Same question, two answers,
-- which is why a // b with an unknown b becomes Int.fdiv.
#eval floor_by 7 (-2)
#eval 7 / (-2)
#eval floor_by (-7) 2
#eval (-7) / 2

theorem python_rounds_down : floor_by 7 (-2) = -4 := by
  rfl

-- Python stops with ZeroDivisionError here; Lean's division must give a
-- value, so the translation lists b ≠ 0 as an obligation.
#eval floor_by 7 0
