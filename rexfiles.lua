-- rexfiles: browse files, SQLite databases and images in a Rex block.
-- Installed by install.sh. Loaded from init.lua with require("rexfiles").
local home = os.getenv("HOME")
local bin = home .. "/.local/bin/rexfiles"

-- The folder the pane is in. The running program's own folder is right even where
-- the shell doesn't report one, or an agent or editor has the pane.
local function folder(ctx)
  local p = rex.block.call("com.superlogical.terminal", "process", { block_id = ctx.block_id })
  if p == nil then return home end
  if p.foreground and p.foreground.cwd then return p.foreground.cwd end
  for _, a in ipairs(p.ancestors or {}) do
    if a.cwd then return a.cwd end
  end
  return home
end

local function open(ctx, path)
  if ctx.server then error("rexfiles is only installed on this Mac", 0) end
  local _, err = rex.session.new_split{
    anchor_id = ctx.block_id,
    direction = "horizontal",
    side      = "after",
    focus     = true,
    layout    = rex.layout.block{
      flavor  = "com.superlogical.terminal.shell",
      options = { command = { bin, path }, cwd = path },
    },
  }
  if err ~= nil then error(err, 0) end
end

rex.action{
  name        = "rexfiles",
  title       = "File Explorer",
  description = "Browse the focused pane's folder beside it",
  keywords    = "files finder fzf sqlite images explorer",
  args        = { path = "string?" },
  run         = function(ctx, args) open(ctx, args.path or folder(ctx)) end,
}

rex.action{
  name        = "screenpipe_files",
  title       = "Screenpipe Files",
  description = "Browse ~/.screenpipe beside the focused pane",
  keywords    = "files database screenshots",
  run         = function(ctx) open(ctx, home .. "/.screenpipe") end,
}

rex.bind("alt+cmd+e", "rexfiles")
rex.bind("alt+shift+cmd+e", "screenpipe_files")

-- Bring the block back after a restart.
rex.set("resume.trust.rexfiles", { command = { bin }, detect = true })
rex.set("resume.trust.rexfiles_path", { command = { bin, rex.match.any }, detect = true })
