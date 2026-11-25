-- PATCH(bones) regression checks: integer edge cases must follow Lua 5.4 and never panic.
local mn, mx = math.mininteger, math.maxinteger

-- modulo: sign of the divisor, no overflow
assert(mn % -1 == 0)
assert(mn % 1 == 0)
assert(-1 % mn == -1)
assert(1 % mn == mn + 1)
assert(mx % -1 == 0)
assert(-7 % 3 == 2)
assert(7 % -3 == -2)
assert(-7 % -3 == -1)
assert(7 % 3 == 1)
assert(5.5 % 2 == 1.5)
assert(-5.5 % 2 == 0.5)
assert(5.5 % -2 == -0.5)
assert(5.5 % math.huge == 5.5)
assert(-5.5 % math.huge == math.huge)

-- floor division rounds towards -inf, mininteger // -1 wraps
assert(mn // -1 == mn)
assert(-7 // 2 == -4)
assert(7 // -2 == -4)
assert(7 // 2 == 3)
assert(-7 // -2 == 3)
assert(-6 // 2 == -3)
assert(7.0 // 2 == 3.0)
assert(-7.0 // 2 == -4.0)

-- shifts: |n| >= 64 gives 0, negative counts reverse direction
assert(1 << 64 == 0)
assert(1 << 63 == mn)
assert(1 << -1 == 0)
assert(2 << -1 == 1)
assert(-1 >> 1 == mx)
assert(-1 >> 64 == 0)
assert(1 >> -1 == 2)
assert(1 << mn == 0)
assert(1 >> mn == 0)

-- integer for loops near the integer limits terminate with the right count
local n = 0
for i = mx - 2, mx do n = n + 1 end
assert(n == 3)
n = 0
for i = mn + 2, mn, -1 do n = n + 1 end
assert(n == 3)
n = 0
for i = mn, mn + 4, 2 do n = n + 1 end
assert(n == 3)
n = 0
for i = mx, mx - 4, -2 do n = n + 1 end
assert(n == 3)
n = 0
for i = 1, 0 do n = n + 1 end
assert(n == 0)
n = 0
for i = 0, mx, mx do n = n + 1 end
assert(n == 2)
n = 0
for i = mx, mn, mn do n = n + 1 end
assert(n == 2)
local last
for i = 1, 10, 3 do last = i end
assert(last == 10)
for i = 10, 1, -4 do last = i end
assert(last == 2)
assert(not pcall(function() for i = 1, 10, 0 do end end))
-- float loops are unchanged
n = 0
for i = 1, 2.5 do n = n + 1 end
assert(n == 2)
n = 0
for i = 0.5, 2, 0.5 do n = n + 1 end
assert(n == 4)

-- float -> integer conversion rejects 2^63
assert(math.tointeger(2^63) == nil)
assert(math.tointeger(-2^63) == mn)
assert(math.tointeger(3.0) == 3)

-- concat length cap
local s = "x"
local ok = pcall(function() for i = 1, 30 do s = s .. s end end)
assert(not ok)
assert(#s <= 1048576)
