-- Load with dofile() after nvim-dap. Keep the editors/ directory layout.
local dap = require('dap')
local here = vim.fn.fnamemodify(debug.getinfo(1, 'S').source:sub(2), ':p:h')
dap.adapters.z42 = function(callback, config)
  if config.request == 'attach' then
    callback({ type = 'executable', command = 'node', args = { here .. '/../vscode/remote-dap.js' } })
  else
    callback({ type = 'executable', command = 'z42d', args = { 'dbg', '--dap' } })
  end
end
vim.filetype.add({ extension = { z42 = 'z42' } })
local configs = dap.configurations.z42 or {}
table.insert(configs, {
  name = 'Launch z42 package', type = 'z42', request = 'launch',
  program = function() return vim.fn.input('Package: ', vim.fn.getcwd() .. '/', 'file') end,
  cwd = '${workspaceFolder}', sourceRoot = '${workspaceFolder}',
})
table.insert(configs, {
  name = 'Attach z42 portable host', type = 'z42', request = 'attach',
  sourceRoot = '${workspaceFolder}', port = 4711,
  packageName = function() return vim.fn.input('Package name: ') end,
  token = function() return vim.env.Z42_DEBUG_TOKEN end,
  browserOrigin = function() return vim.env.Z42_DEBUG_ORIGIN end,
})
dap.configurations.z42 = configs
