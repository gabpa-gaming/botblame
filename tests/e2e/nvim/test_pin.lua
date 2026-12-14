package.path = os.getenv('BB_TESTS') .. '/?.lua;' .. package.path
local t = require('common')
t.run(function()
  t.open('a.txt')
  t.run_action(t.actions(0, 0), "Pin lines (agent can't edit)")
  local pins = os.getenv('BB_REPO') .. '/.git/botblame/pins.json'
  t.wait(function() return vim.fn.filereadable(pins) == 1 end, 'pins.json missing')
  local p = vim.json.decode(table.concat(vim.fn.readfile(pins), '\n')).pins[1]
  t.check(p.path == 'a.txt' and p.anchor_lines[1] == 'old1', vim.inspect(p))
  t.wait(function()
    for _, d in ipairs(vim.diagnostic.get(0)) do
      if d.message:find('pinned', 1, true) and d.lnum == 0 then return true end
    end
    return false
  end, 'no pin diagnostic')
  t.wait(function()
    for _, h in ipairs(vim.lsp.inlay_hint.get({ bufnr = 0 })) do
      local label = h.inlay_hint.label
      if type(label) == 'table' then label = label[1].value end
      if label:find('pinned', 1, true) then return true end
    end
    return false
  end, 'no pin inlay hint')
end)
