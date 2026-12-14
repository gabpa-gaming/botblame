package.path = os.getenv('BB_TESTS') .. '/?.lua;' .. package.path
local t = require('common')
t.run(function()
  t.open('a.txt')
  t.wait(function() return #vim.diagnostic.get(0) == 1 end, 'no initial diagnostic')
  t.run_action(t.actions(1, 2), 'Revert agent change')
  -- Real Neovim applies the server's edit: the pre-agent text is back.
  t.wait(function()
    return vim.deep_equal(vim.api.nvim_buf_get_lines(0, 0, -1, false), { 'old1', 'old2', 'old3' })
  end, 'buffer not reverted: ' .. vim.inspect(vim.api.nvim_buf_get_lines(0, 0, -1, false)))
  local queue = os.getenv('BB_REPO') .. '/.git/botblame/queue.jsonl'
  t.wait(function() return vim.fn.filereadable(queue) == 1 end, 'revert notice not queued')
  local item = vim.json.decode(vim.fn.readfile(queue)[1])
  t.check(item.kind == 'revert', 'kind ' .. tostring(item.kind))
  t.check(item.text:find('REVERTED', 1, true), item.text)
end)
