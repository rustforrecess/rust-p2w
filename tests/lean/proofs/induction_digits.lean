-- fun_induction: one case per branch of digits, already unfolded.
def digits (n : Int) : Int :=
  if n < 10 then
    1
  else
    1 + digits (n / 10)
termination_by n.toNat
decreasing_by all_goals omega

theorem digits_pos (n : Int) : digits n ≥ 1 := by
  fun_induction digits n
  trace_state
  all_goals omega
