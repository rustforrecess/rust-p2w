-- sum_to adds 0, 1, 2, ... up to n - 1. Lean runs it as sum_to.loop, a
-- function that calls itself with the next total and the next i.
#eval sum_to 5
#eval sum_to 0
#eval sum_to (-3)
