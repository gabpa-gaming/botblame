package.path = os.getenv('BB_TESTS') .. '/?.lua;' .. package.path
local t = require('common')
t.run(function()
  t.open('a.txt')
  t.wait(function()
    for _, h in ipairs(vim.lsp.inlay_hint.get({ bufnr = 0 })) do
      local label = h.inlay_hint.label
      if type(label) == 'table' then label = label[1].value end
      if label:find('◆ turn 1', 1, true) then return h.inlay_hint.position.line == 1 end
    end
    return false
  end, 'no hunk inlay hint on the first line of the agent hunk')
end)
