package.path = os.getenv('BB_TESTS') .. '/?.lua;' .. package.path
local t = require('common')
t.run(function()
  local file = t.open('a.txt')
  t.wait(function() return #vim.diagnostic.get(0) == 1 end, 'no initial diagnostic')
  -- Insert an @agent comment above the second agent line and save.
  vim.api.nvim_buf_set_lines(0, 2, 2, false, { '// @agent why AGENT2?' })
  vim.cmd('write')
  local queue = os.getenv('BB_REPO') .. '/.git/botblame/queue.jsonl'
  t.wait(function() return vim.fn.filereadable(queue) == 1 and #vim.fn.readfile(queue) == 1 end, 'item not queued')
  -- Real Neovim applies the server's workspace/applyEdit: the comment leaves the buffer.
  t.wait(function()
    return not table.concat(vim.api.nvim_buf_get_lines(0, 0, -1, false), '\n'):find('@agent', 1, true)
  end, 'comment still in buffer')
  local item = vim.json.decode(vim.fn.readfile(queue)[1])
  t.check(item.text == 'why AGENT2?', 'text: ' .. tostring(item.text))
  t.check(item.anchor == 'AGENT2', 'anchor: ' .. tostring(item.anchor))
  t.check(item.status == 'pending', 'status')
  -- Inlay hints: the anchor line shows the queued state.
  t.wait(function()
    local hints = vim.lsp.inlay_hint.get({ bufnr = 0 })
    for _, h in ipairs(hints) do
      local label = h.inlay_hint.label
      if type(label) == 'table' then label = label[1].value end
      if label:find('queued', 1, true) then return true end
    end
    return false
  end, 'no queued inlay hint')
end)
