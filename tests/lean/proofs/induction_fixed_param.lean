-- n is passed unchanged: it keeps its name and comes first; i becomes x✝.
def tens_between (i n : Int) : Int :=
  if i ≥ n then
    0
  else
    1 + tens_between (i + 10) n
termination_by (n - i).toNat
decreasing_by all_goals omega

theorem tb_nonneg (i n : Int) : tens_between i n ≥ 0 := by
  fun_induction tens_between i n
  trace_state
  all_goals omega
