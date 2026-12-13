-- Whatever n is, the half and the remainder rebuild it.
theorem rebuild (n : Int) : 2 * halve n + parity n = n := by
  unfold halve parity
  trace_state
  omega
