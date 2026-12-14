package.path = os.getenv('BB_TESTS') .. '/?.lua;' .. package.path
local t = require('common')
t.run(function()
  t.open('a.txt')
  local h = t.hover(1)
  t.check(h ~= nil, 'no hover on agent line')
  t.check(h.contents.value:find('rewrite the middle', 1, true), 'prompt missing: ' .. vim.inspect(h))
  t.check(t.hover(0) == nil, 'old line should have no hover')
end)
