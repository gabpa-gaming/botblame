local M = {}

function M.fail(msg)
  io.stderr:write('FAIL: ' .. tostring(msg) .. '\n')
  vim.cmd('cquit 1')
end

-- Run `fn`; any error fails the test, success quits cleanly.
function M.run(fn)
  local ok, err = pcall(fn)
  if not ok then M.fail(err) end
  vim.cmd('qa!')
end

function M.check(cond, msg)
  if not cond then error(msg or 'assertion failed', 2) end
end

-- Open <BB_REPO>/<name> and wait for the botblame client to attach.
function M.open(name)
  local file = os.getenv('BB_REPO') .. '/' .. name
  vim.cmd('edit ' .. vim.fn.fnameescape(file))
  local attached = vim.wait(10000, function()
    return #vim.lsp.get_clients({ bufnr = 0, name = 'botblame' }) > 0
  end, 50)
  M.check(attached, 'botblame client did not attach')
  return file
end

function M.wait(cond, msg, ms)
  M.check(vim.wait(ms or 10000, cond, 50), msg or 'timeout')
end

function M.hover(line0)
  local params = { textDocument = vim.lsp.util.make_text_document_params(0), position = { line = line0, character = 0 } }
  local res = vim.lsp.buf_request_sync(0, 'textDocument/hover', params, 5000)
  for _, r in pairs(res or {}) do
    if r.result then return r.result end
  end
  return nil
end

return M
