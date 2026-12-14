package.path = os.getenv('BB_TESTS') .. '/?.lua;' .. package.path
local t = require('common')
t.run(function()
  t.open('a.txt')
  t.wait(function() return #vim.diagnostic.get(0) == 1 end, 'no initial diagnostic')
  vim.api.nvim_buf_set_lines(0, 0, 0, false, { 'x1', 'x2', 'x3' }) -- not saved
  t.wait(function()
    local d = vim.diagnostic.get(0)
    return #d == 1 and d[1].lnum == 4
  end, 'diagnostic did not follow the drift')
  t.check(t.hover(4) ~= nil, 'hover on drifted agent line')
  t.check(t.hover(1) == nil, 'hover on drifted old line')
end)
