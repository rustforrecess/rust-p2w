-- omega reasons by cases on an `if` it finds; one `split` is enough here.
def clamp (x lo hi : Int) : Int :=
  if x < lo then
    lo
  else if x > hi then
    hi
  else
    x

theorem ok (x lo hi : Int) (h : lo ≤ hi) : clamp x lo hi ≤ hi := by
  unfold clamp
  split <;> omega
