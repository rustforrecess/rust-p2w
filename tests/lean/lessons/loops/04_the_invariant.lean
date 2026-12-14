-- What stays true every time round the loop: if total and i start
-- non-negative, the loop's answer is non-negative. Induction on the loop
-- makes that the induction hypothesis.
theorem sum_to_loop_nonneg (n total i : Int) (h1 : total ≥ 0) (h2 : i ≥ 0) :
    sum_to.loop n total i ≥ 0 := by
  fun_induction sum_to.loop n total i
  trace_state
  all_goals omega
