-- Theorems about loops.py. A loop's helper calls itself, so induction
-- follows it: the induction hypothesis is the loop invariant.

-- While total and i start non-negative, the total stays non-negative.
theorem sum_to_loop_nonneg (n total i : Int) (h1 : total ≥ 0) (h2 : i ≥ 0) :
    sum_to.loop n total i ≥ 0 := by
  fun_induction sum_to.loop n total i
  trace_state
  all_goals omega

#eval sum_to 10
#eval halve_until_small 100
#eval threes_between 1 10
