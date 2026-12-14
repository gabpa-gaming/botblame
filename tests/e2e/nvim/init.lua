-- Minimal config for the botblame e2e tests: only botblame is configured.
vim.lsp.config('botblame', {
  cmd = { 'botblame', 'lsp' },
  root_markers = { '.git' },
  filetypes = { 'text', 'rust', 'python', 'typescript', 'javascript', 'go', 'lua', 'c', 'cpp' },
})
vim.lsp.enable('botblame')
vim.lsp.inlay_hint.enable(true)
vim.o.swapfile = false
