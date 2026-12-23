-- The promises of contracts.py that `p2w prove contracts.py` proves, each as
-- that command proves it (`p2w prove contracts.py --lean` writes this file's
-- theorems; a test in src/lean.rs keeps the two in step): a loop's by
-- induction on its helper, the rest by unfolding. tools/lean_prove_diff.py
-- puts them after `p2w lean contracts.py` and checks the file in real Lean
-- and in `p2w prove`.

theorem throttle_ensures (speed : Int) : throttle speed ≥ 0 := by
  unfold throttle
  omega

theorem throttle_ensures2 (speed : Int) : throttle speed ≤ 100 := by
  unfold throttle
  omega

theorem keep_within_ensures (reading low high : Int) (h : low ≤ high) : low ≤ keep_within reading low high ∧ keep_within reading low high ≤ high := by
  unfold keep_within
  omega

theorem faster_wheel_ensures (left right : Int) : faster_wheel left right ≥ left ∧ faster_wheel left right ≥ right := by
  unfold faster_wheel
  omega

theorem there_and_back_ensures (steps : Int) : there_and_back steps % 2 = 0 := by
  unfold there_and_back
  omega

theorem after_trip_ensures (battery drain : Int) (h : battery ≥ 0) (h2 : drain ≥ 0) : after_trip battery drain ≥ 0 ∧ after_trip battery drain ≤ battery := by
  unfold after_trip
  omega

theorem paces_loop_ensures (laps total i : Int) (inv : total = 3 * i) (inv2 : i ≤ laps) : paces.loop laps total i = 3 * laps := by
  fun_induction paces.loop laps total i
  all_goals omega

theorem paces_ensures (laps : Int) (h : laps ≥ 0) : paces laps = 3 * laps := by
  unfold paces
  exact paces_loop_ensures laps 0 0 (by omega) (by omega)

theorem load_loop_ensures (boxes weight b : Int) (inv : weight = 5 * b + 2) (inv2 : b ≤ boxes) : load.loop boxes weight b = 5 * boxes + 2 := by
  fun_induction load.loop boxes weight b
  all_goals omega

theorem load_ensures (boxes : Int) (h : boxes ≥ 0) : load boxes = 5 * boxes + 2 := by
  unfold load
  exact load_loop_ensures boxes 2 0 (by omega) (by omega)

theorem drain_to_reserve_loop_ensures (charge level : Int) (inv : level ≤ charge) : drain_to_reserve.loop charge level ≤ 20 := by
  fun_induction drain_to_reserve.loop charge level
  all_goals omega

theorem drain_to_reserve_ensures (charge : Int) : drain_to_reserve charge ≤ 20 := by
  unfold drain_to_reserve
  exact drain_to_reserve_loop_ensures charge charge (by omega)

theorem countdown_loop_ensures (start left : Int) (inv : left ≥ 0) : countdown.loop start left = 0 := by
  fun_induction countdown.loop start left
  all_goals omega

theorem countdown_ensures (start : Int) (h : start ≥ 0) : countdown start = 0 := by
  unfold countdown
  exact countdown_loop_ensures start start (by omega)

theorem fill_loop_ensures (size level : Int) (h : size ≥ 10) (inv : level ≤ 10) : fill.loop size level ≤ size := by
  fun_induction fill.loop size level
  all_goals omega

theorem fill_ensures (size : Int) (h : size ≥ 10) : fill size ≤ size := by
  unfold fill
  exact fill_loop_ensures size 0 h (by omega)

theorem drive_loop_ensures (charge boost steps : Int) (inv : steps ≥ 0) : drive.loop charge boost steps ≥ 0 := by
  fun_induction drive.loop charge boost steps
  all_goals omega

theorem drive_ensures (charge boost : Int) : drive charge boost ≥ 0 := by
  unfold drive
  exact drive_loop_ensures charge boost 0 (by omega)

theorem trip_loop2_ensures (out back paces i j : Int) (inv : paces = 3 * out + 2 * j) (inv2 : j ≤ back) : trip.loop2 out back paces i j = 3 * out + 2 * back := by
  fun_induction trip.loop2 out back paces i j
  all_goals omega

theorem trip_loop_ensures (out back paces i : Int) (h2 : back ≥ 0) (inv : paces = 3 * i) (inv2 : i ≤ out) : trip.loop out back paces i = 3 * out + 2 * back := by
  fun_induction trip.loop out back paces i
  · omega
  · exact trip_loop2_ensures _ _ _ _ _ (by omega) (by omega)

theorem trip_ensures (out back : Int) (h : out ≥ 0) (h2 : back ≥ 0) : trip out back = 3 * out + 2 * back := by
  unfold trip
  exact trip_loop_ensures out back 0 0 h2 (by omega) (by omega)

theorem charge_then_rest_loop3_ensures (cells limit level c k : Int) (inv : 0 ≤ level ∧ level ≤ limit) : 0 ≤ charge_then_rest.loop3 cells limit level c k ∧ charge_then_rest.loop3 cells limit level c k ≤ limit := by
  fun_induction charge_then_rest.loop3 cells limit level c k
  all_goals omega

theorem charge_then_rest_loop2_ensures (cells limit level c : Int) (inv : 0 ≤ level ∧ level ≤ limit) : 0 ≤ charge_then_rest.loop2 cells limit level c ∧ charge_then_rest.loop2 cells limit level c ≤ limit := by
  fun_induction charge_then_rest.loop2 cells limit level c
  · omega
  · exact charge_then_rest_loop3_ensures _ _ _ _ _ (by omega)

theorem charge_then_rest_loop_ensures (cells limit level c : Int) (inv : 0 ≤ level ∧ level ≤ limit) : 0 ≤ charge_then_rest.loop cells limit level c ∧ charge_then_rest.loop cells limit level c ≤ limit := by
  fun_induction charge_then_rest.loop cells limit level c
  · exact charge_then_rest_loop2_ensures _ _ _ _ (by omega)
  · omega
  · exact charge_then_rest_loop2_ensures _ _ _ _ (by omega)

theorem charge_then_rest_ensures (cells limit : Int) (h : limit ≥ 0) : 0 ≤ charge_then_rest cells limit ∧ charge_then_rest cells limit ≤ limit := by
  unfold charge_then_rest
  exact charge_then_rest_loop_ensures cells limit 0 0 (by omega)

theorem geared_loop_ensures (steps gear stride moved i : Int) (inv : 0 ≤ i ∧ i ≤ steps) (inv2 : 1 ≤ stride ∧ stride ≤ 3) (inv3 : 0 ≤ moved ∧ moved ≤ 3 * i) : geared.loop steps gear stride moved i ≥ 0 := by
  fun_induction geared.loop steps gear stride moved i
  all_goals omega

theorem geared_ensures (steps gear : Int) (h : steps ≥ 0) : geared steps gear ≥ 0 := by
  unfold geared
  split
  · omega
  · split
    · exact geared_loop_ensures steps gear 1 0 0 (by omega) (by omega) (by omega)
    · split
      · exact geared_loop_ensures steps gear 2 0 0 (by omega) (by omega) (by omega)
      · exact geared_loop_ensures steps gear 3 0 0 (by omega) (by omega) (by omega)

theorem geared_loop_ensures2 (steps gear stride moved i : Int) (inv : 0 ≤ i ∧ i ≤ steps) (inv2 : 1 ≤ stride ∧ stride ≤ 3) (inv3 : 0 ≤ moved ∧ moved ≤ 3 * i) : geared.loop steps gear stride moved i ≤ 3 * steps := by
  fun_induction geared.loop steps gear stride moved i
  all_goals omega

theorem geared_ensures2 (steps gear : Int) (h : steps ≥ 0) : geared steps gear ≤ 3 * steps := by
  unfold geared
  split
  · omega
  · split
    · exact geared_loop_ensures2 steps gear 1 0 0 (by omega) (by omega) (by omega)
    · split
      · exact geared_loop_ensures2 steps gear 2 0 0 (by omega) (by omega) (by omega)
      · exact geared_loop_ensures2 steps gear 3 0 0 (by omega) (by omega) (by omega)

theorem plant_loop2_ends (rows seeds r c : Int) (inv : 0 ≤ c ∧ c ≤ 4) (inv2 : seeds = 4 * r + c) : (0 ≤ plant.loop2.c rows seeds r c ∧ plant.loop2.c rows seeds r c ≤ 4) ∧ plant.loop2.seeds rows seeds r c = 4 * r + plant.loop2.c rows seeds r c ∧ ¬plant.loop2.c rows seeds r c < 4 := by
  fun_induction plant.loop2.c rows seeds r c
  all_goals unfold plant.loop2.seeds
  all_goals omega

theorem plant_loop_ensures (rows seeds r : Int) (inv : 0 ≤ r ∧ r ≤ rows) (inv2 : seeds = 4 * r) : plant.loop rows seeds r = 4 * rows := by
  fun_induction plant.loop rows seeds r
  · rename_i seeds r hc ih
    have ends := plant_loop2_ends rows seeds r 0 (by omega) (by omega)
    omega
  · omega

theorem plant_ensures (rows : Int) (h : rows ≥ 0) : plant rows = 4 * rows := by
  unfold plant
  exact plant_loop_ensures rows 0 0 (by omega) (by omega)

theorem pack_loop2_ends (bins cap load b item : Int) (inv : 0 ≤ load ∧ load ≤ cap) : 0 ≤ pack.loop2.load bins cap load b item ∧ pack.loop2.load bins cap load b item ≤ cap := by
  fun_induction pack.loop2.load bins cap load b item
  all_goals omega

theorem pack_loop_ensures (bins cap load b : Int) (inv : 0 ≤ load ∧ load ≤ cap) : 0 ≤ pack.loop bins cap load b ∧ pack.loop bins cap load b ≤ cap := by
  fun_induction pack.loop bins cap load b
  · rename_i load b hc ih
    have ends := pack_loop2_ends bins cap load b 0 (by omega)
    omega
  · omega

theorem pack_ensures (bins cap : Int) (h : cap ≥ 0) : 0 ≤ pack bins cap ∧ pack bins cap ≤ cap := by
  unfold pack
  exact pack_loop_ensures bins cap 0 0 (by omega)

