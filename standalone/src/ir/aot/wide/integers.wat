(module
  (memory 1)
  (global $next (mut i32) (i32.const 8))

  ;; A handle points to a length, sign, and little-endian base-2^32 limbs.
  ;; The compiler places immutable constants before the allocation cursor.
  (func $new (param $len i32) (param $negative i32) (result i32)
    (local $ptr i32) (local $end i64) (local $pages i32)
    (local.set $ptr (global.get $next))
    (local.set $end
      (i64.add (i64.extend_i32_u (local.get $ptr))
        (i64.add (i64.const 8) (i64.shl (i64.extend_i32_u (local.get $len)) (i64.const 2)))))
    (if (i64.gt_u (local.get $end) (i64.const 0x7fff0000)) (then unreachable))
    (local.set $pages
      (i32.wrap_i64 (i64.shr_u (i64.add (local.get $end) (i64.const 65535)) (i64.const 16))))
    (if (i32.gt_u (local.get $pages) (memory.size))
      (then
        (if (i32.eq (memory.grow (i32.sub (local.get $pages) (memory.size))) (i32.const -1))
          (then unreachable))))
    (global.set $next (i32.wrap_i64 (local.get $end)))
    (i32.store (local.get $ptr) (local.get $len))
    (i32.store offset=4 (local.get $ptr) (local.get $negative))
    (local.get $ptr))

  (func $address (param $ptr i32) (param $index i32) (result i32)
    (i32.add (local.get $ptr) (i32.add (i32.const 8) (i32.shl (local.get $index) (i32.const 2)))))

  (func $limb (param $ptr i32) (param $index i32) (result i64)
    (if (result i64) (i32.lt_u (local.get $index) (i32.load (local.get $ptr)))
      (then (i64.extend_i32_u (i32.load (call $address (local.get $ptr) (local.get $index)))))
      (else (i64.const 0))))

  (func $finish (param $ptr i32) (result i64)
    (local $len i32)
    (local.set $len (i32.load (local.get $ptr)))
    (block $done
      (loop $trim
        (br_if $done (i32.eqz (local.get $len)))
        (br_if $done
          (i32.load (call $address (local.get $ptr) (i32.sub (local.get $len) (i32.const 1)))))
        (local.set $len (i32.sub (local.get $len) (i32.const 1)))
        (br $trim)))
    (i32.store (local.get $ptr) (local.get $len))
    (if (i32.eqz (local.get $len)) (then (i32.store offset=4 (local.get $ptr) (i32.const 0))))
    (i64.extend_i32_u (local.get $ptr)))

  (func $absolute-compare (param $left i32) (param $right i32) (result i32)
    (local $i i32) (local $other i32) (local $a i32) (local $b i32)
    (local.set $i (i32.load (local.get $left)))
    (local.set $other (i32.load (local.get $right)))
    (if (i32.ne (local.get $i) (local.get $other))
      (then (return (select (i32.const -1) (i32.const 1) (i32.lt_u (local.get $i) (local.get $other))))))
    (block $same
      (loop $scan
        (br_if $same (i32.eqz (local.get $i)))
        (local.set $i (i32.sub (local.get $i) (i32.const 1)))
        (local.set $a (i32.load (call $address (local.get $left) (local.get $i))))
        (local.set $b (i32.load (call $address (local.get $right) (local.get $i))))
        (if (i32.ne (local.get $a) (local.get $b))
          (then (return (select (i32.const -1) (i32.const 1) (i32.lt_u (local.get $a) (local.get $b))))))
        (br $scan)))
    (i32.const 0))

  (func $compare (export "compare") (param $left i64) (param $right i64) (result i32)
    (local $a i32) (local $b i32) (local $negative i32) (local $order i32)
    (local.set $a (i32.wrap_i64 (local.get $left)))
    (local.set $b (i32.wrap_i64 (local.get $right)))
    (local.set $negative (i32.load offset=4 (local.get $a)))
    (if (i32.ne (local.get $negative) (i32.load offset=4 (local.get $b)))
      (then (return (select (i32.const -1) (i32.const 1) (local.get $negative)))))
    (local.set $order (call $absolute-compare (local.get $a) (local.get $b)))
    (select (i32.sub (i32.const 0) (local.get $order)) (local.get $order) (local.get $negative)))

  (func (export "equal") (param $left i64) (param $right i64) (result i32)
    (if (result i32) (i64.le_u (local.get $left) (i64.const 1))
      (then (i64.eq (local.get $left) (local.get $right)))
      (else (i32.eqz (call $compare (local.get $left) (local.get $right))))))

  (func $absolute-add (param $left i32) (param $right i32) (param $negative i32) (result i64)
    (local $size i32) (local $out i32) (local $i i32) (local $carry i64) (local $sum i64)
    (local.set $size
      (select (i32.load (local.get $left)) (i32.load (local.get $right))
        (i32.ge_u (i32.load (local.get $left)) (i32.load (local.get $right)))))
    (local.set $out (call $new (i32.add (local.get $size) (i32.const 1)) (local.get $negative)))
    (block $done
      (loop $step
        (br_if $done (i32.ge_u (local.get $i) (local.get $size)))
        (local.set $sum
          (i64.add (local.get $carry)
            (i64.add (call $limb (local.get $left) (local.get $i)) (call $limb (local.get $right) (local.get $i)))))
        (i32.store (call $address (local.get $out) (local.get $i)) (i32.wrap_i64 (local.get $sum)))
        (local.set $carry (i64.shr_u (local.get $sum) (i64.const 32)))
        (local.set $i (i32.add (local.get $i) (i32.const 1)))
        (br $step)))
    (i32.store (call $address (local.get $out) (local.get $i)) (i32.wrap_i64 (local.get $carry)))
    (call $finish (local.get $out)))

  (func $absolute-sub (param $left i32) (param $right i32) (param $negative i32) (result i64)
    (local $out i32)
    (local.set $out (call $new (i32.load (local.get $left)) (local.get $negative)))
    (call $subtract-words (local.get $out) (local.get $left) (local.get $right))
    (call $finish (local.get $out)))

  ;; out may alias left. The caller has established |left| >= |right|.
  (func $subtract-words (param $out i32) (param $left i32) (param $right i32)
    (local $size i32) (local $i i32) (local $borrow i64) (local $a i64) (local $b i64)
    (local.set $size (i32.load (local.get $left)))
    (block $done
      (loop $step
        (br_if $done (i32.ge_u (local.get $i) (local.get $size)))
        (local.set $a (call $limb (local.get $left) (local.get $i)))
        (local.set $b (i64.add (call $limb (local.get $right) (local.get $i)) (local.get $borrow)))
        (i32.store (call $address (local.get $out) (local.get $i))
          (i32.wrap_i64 (i64.sub (local.get $a) (local.get $b))))
        (local.set $borrow (i64.extend_i32_u (i64.lt_u (local.get $a) (local.get $b))))
        (local.set $i (i32.add (local.get $i) (i32.const 1)))
        (br $step))))

  (func $add-or-sub (param $left i32) (param $right i32) (param $subtract i32) (result i64)
    (local $left-sign i32) (local $right-sign i32)
    (local.set $left-sign (i32.load offset=4 (local.get $left)))
    (local.set $right-sign (i32.xor (i32.load offset=4 (local.get $right)) (local.get $subtract)))
    (if (i32.eq (local.get $left-sign) (local.get $right-sign))
      (then (return (call $absolute-add (local.get $left) (local.get $right) (local.get $left-sign)))))
    (if (result i64) (i32.lt_s (call $absolute-compare (local.get $left) (local.get $right)) (i32.const 0))
      (then (call $absolute-sub (local.get $right) (local.get $left) (local.get $right-sign)))
      (else (call $absolute-sub (local.get $left) (local.get $right) (local.get $left-sign)))))

  (func (export "add") (param $left i64) (param $right i64) (result i64)
    (call $add-or-sub (i32.wrap_i64 (local.get $left)) (i32.wrap_i64 (local.get $right)) (i32.const 0)))

  (func (export "sub") (param $left i64) (param $right i64) (result i64)
    (call $add-or-sub (i32.wrap_i64 (local.get $left)) (i32.wrap_i64 (local.get $right)) (i32.const 1)))

  (func (export "neg") (param $operand i64) (result i64)
    (local $ptr i32) (local $out i32) (local $size i32)
    (local.set $ptr (i32.wrap_i64 (local.get $operand)))
    (local.set $size (i32.load (local.get $ptr)))
    (if (i32.eqz (local.get $size)) (then (return (local.get $operand))))
    (local.set $out
      (call $new (local.get $size) (i32.xor (i32.load offset=4 (local.get $ptr)) (i32.const 1))))
    (memory.copy
      (call $address (local.get $out) (i32.const 0)) (call $address (local.get $ptr) (i32.const 0))
      (i32.shl (local.get $size) (i32.const 2)))
    (i64.extend_i32_u (local.get $out)))

  (func (export "mul") (param $left i64) (param $right i64) (result i64)
    (local $a i32) (local $b i32) (local $m i32) (local $n i32) (local $out i32)
    (local $i i32) (local $j i32) (local $address i32) (local $carry i64) (local $sum i64)
    (local.set $a (i32.wrap_i64 (local.get $left)))
    (local.set $b (i32.wrap_i64 (local.get $right)))
    (local.set $m (i32.load (local.get $a)))
    (local.set $n (i32.load (local.get $b)))
    (local.set $out
      (call $new (i32.add (local.get $m) (local.get $n))
        (i32.xor (i32.load offset=4 (local.get $a)) (i32.load offset=4 (local.get $b)))))
    (memory.fill (call $address (local.get $out) (i32.const 0)) (i32.const 0)
      (i32.shl (i32.add (local.get $m) (local.get $n)) (i32.const 2)))
    (block $done
      (loop $rows
        (br_if $done (i32.ge_u (local.get $i) (local.get $m)))
        (local.set $j (i32.const 0))
        (local.set $carry (i64.const 0))
        (block $row-done
          (loop $columns
            (br_if $row-done (i32.ge_u (local.get $j) (local.get $n)))
            (local.set $address (call $address (local.get $out) (i32.add (local.get $i) (local.get $j))))
            (local.set $sum
              (i64.add
                (i64.mul (call $limb (local.get $a) (local.get $i)) (call $limb (local.get $b) (local.get $j)))
                (i64.add (local.get $carry) (i64.extend_i32_u (i32.load (local.get $address))))))
            (i32.store (local.get $address) (i32.wrap_i64 (local.get $sum)))
            (local.set $carry (i64.shr_u (local.get $sum) (i64.const 32)))
            (local.set $j (i32.add (local.get $j) (i32.const 1)))
            (br $columns)))
        (i32.store (call $address (local.get $out) (i32.add (local.get $i) (local.get $n)))
          (i32.wrap_i64 (local.get $carry)))
        (local.set $i (i32.add (local.get $i) (i32.const 1)))
        (br $rows)))
    (call $finish (local.get $out)))

  ;; The remainder has space for one carry word beyond the divisor's length.
  (func $shift-in (param $remainder i32) (param $carry i32)
    (local $size i32) (local $i i32) (local $address i32) (local $word i32)
    (local.set $size (i32.load (local.get $remainder)))
    (block $done
      (loop $step
        (br_if $done (i32.eq (local.get $i) (local.get $size)))
        (local.set $address (call $address (local.get $remainder) (local.get $i)))
        (local.set $word (i32.load (local.get $address)))
        (i32.store (local.get $address)
          (i32.or (i32.shl (local.get $word) (i32.const 1)) (local.get $carry)))
        (local.set $carry (i32.shr_u (local.get $word) (i32.const 31)))
        (local.set $i (i32.add (local.get $i) (i32.const 1)))
        (br $step)))
    (if (local.get $carry)
      (then
        (i32.store (call $address (local.get $remainder) (local.get $size)) (local.get $carry))
        (i32.store (local.get $remainder) (i32.add (local.get $size) (i32.const 1))))))

  (func $increment (param $number i32)
    (local $i i32) (local $address i32) (local $digit i32)
    (block $done
      (loop $carry
        (local.set $address (call $address (local.get $number) (local.get $i)))
        (local.set $digit (i32.add (i32.load (local.get $address)) (i32.const 1)))
        (i32.store (local.get $address) (local.get $digit))
        (br_if $done (local.get $digit))
        (local.set $i (i32.add (local.get $i) (i32.const 1)))
        (br $carry))))

  (func $divide (param $left i32) (param $right i32) (result i64 i64)
    (local $quotient i32) (local $remainder i32) (local $qlen i32) (local $rlen i32)
    (local $i i32) (local $bit i32) (local $word i32) (local $digit i32)
    (local.set $i (i32.load (local.get $left)))
    (local.set $rlen (i32.load (local.get $right)))
    (if (i32.eqz (local.get $rlen)) (then unreachable))
    (local.set $qlen (i32.add (local.get $i) (i32.const 1)))
    (local.set $quotient
      (call $new (local.get $qlen)
        (i32.xor (i32.load offset=4 (local.get $left)) (i32.load offset=4 (local.get $right)))))
    (memory.fill (call $address (local.get $quotient) (i32.const 0))
      (i32.const 0) (i32.shl (local.get $qlen) (i32.const 2)))
    (local.set $remainder (call $new (i32.add (local.get $rlen) (i32.const 1)) (i32.const 0)))
    (i32.store (local.get $remainder) (i32.const 0))
    (block $done
      (loop $words
        (br_if $done (i32.eqz (local.get $i)))
        (local.set $i (i32.sub (local.get $i) (i32.const 1)))
        (local.set $word (i32.load (call $address (local.get $left) (local.get $i))))
        (local.set $bit (i32.const 32))
        (local.set $digit (i32.const 0))
        (loop $bits
          (local.set $bit (i32.sub (local.get $bit) (i32.const 1)))
          (call $shift-in (local.get $remainder)
            (i32.and (i32.shr_u (local.get $word) (local.get $bit)) (i32.const 1)))
          (if (i32.ge_s (call $absolute-compare (local.get $remainder) (local.get $right)) (i32.const 0))
            (then
              (call $subtract-words (local.get $remainder) (local.get $remainder) (local.get $right))
              (drop (call $finish (local.get $remainder)))
              (local.set $digit (i32.or (local.get $digit) (i32.shl (i32.const 1) (local.get $bit))))))
          (br_if $bits (local.get $bit)))
        (i32.store (call $address (local.get $quotient) (local.get $i)) (local.get $digit))
        (br $words)))
    ;; A negative dividend with a nonzero remainder needs one more unit of
    ;; quotient magnitude. Replace the remainder by |right| - remainder.
    (if (i32.and (i32.load offset=4 (local.get $left))
                 (i32.ne (i32.load (local.get $remainder)) (i32.const 0)))
      (then
        (call $increment (local.get $quotient))
        (local.set $remainder (i32.wrap_i64 (call $absolute-sub (local.get $right) (local.get $remainder) (i32.const 0))))))
    (call $finish (local.get $quotient))
    (i64.extend_i32_u (local.get $remainder)))

  (func (export "div") (param $left i64) (param $right i64) (result i64)
    (call $divide (i32.wrap_i64 (local.get $left)) (i32.wrap_i64 (local.get $right)))
    (drop))

  (func (export "mod") (param $left i64) (param $right i64) (result i64)
    (local $remainder i64)
    (call $divide (i32.wrap_i64 (local.get $left)) (i32.wrap_i64 (local.get $right)))
    (local.set $remainder)
    (drop)
    (local.get $remainder))
)
