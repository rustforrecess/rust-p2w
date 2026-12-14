-- Three branches, three cases; the conditions on the way are h✝¹ and h✝.
def days (y : Int) : Int :=
  if y % 400 = 0 then
    366
  else if y % 100 = 0 then
    365
  else if y % 4 = 0 then
    366
  else
    365

def sevens (n : Int) : Int :=
  if n < 7 then
    0
  else if n < 14 then
    1
  else
    2 + sevens (n - 14)
termination_by n.toNat
decreasing_by all_goals omega

theorem sevens_nonneg (n : Int) : sevens n ≥ 0 := by
  fun_induction sevens n
  trace_state
  all_goals omega
