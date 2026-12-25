# rexfiles

A file explorer for [Rex](https://www.superlogical.com/rex) that opens beside your
terminal. It previews code, Markdown, images, SQLite databases and Parquet files.

```text
 1 Files   2 Database   3 Images                                 ~/bookshop/data/shop.sqlite

 books                       4│ books                                 rows 1–4, newest first
 orders                      3│
                              │ id  title    author         price
                              │ 4   Beloved  Toni Morrison  10.25
                              │ 3   Ulysses  James Joyce    12
                              │ 2   Emma     Jane Austen    6.5
                              │ 1   Dune     Frank Herbert  9.99
                              │
                              │ row 1 of 4

? keys  enter open row  : SQL  n/p page  h/l columns  a all tables  / filter
```

## Install

You need:

- macOS
- [Rex](https://www.superlogical.com/rex/docs/installation), with its `rex` command on your `PATH`
- [Rust](https://rustup.rs) 1.89 or newer
- [fzf](https://github.com/junegunn/fzf), for finding files: `brew install fzf`

Then:

```sh
git clone https://github.com/dhruvdabhi101/rexfiles.git
cd rexfiles
./install.sh
```

The script builds rexfiles and then:

- copies the program to `~/.local/bin/rexfiles`
- copies the shortcuts to `~/.config/rex/rexfiles.lua`
- adds `require("rexfiles")` to `~/.config/rex/init.lua`
- reloads the Rex config

To update, run `git pull` and `./install.sh` again. This replaces
`~/.config/rex/rexfiles.lua`, so make any changes to the shortcuts in this repo's copy.

## Open it

| Shortcut | Opens |
|---|---|
| Option+Cmd+E | the focused pane's folder, in a split beside it |
| Option+Shift+Cmd+E | `~/.screenpipe`, if you use [screenpipe](https://github.com/screenpipe/screenpipe) |

If `~/.local/bin` is on your `PATH`, you can also run it from any Rex terminal:

```sh
rexfiles                 # the current folder
rexfiles ~/Work          # another folder
rexfiles data/app.db     # straight into a database
```

If you had it open when Rex restarted, Rex opens it again.

## What it does

**Files** is a folder tree with a preview beside it.

- Code is coloured to match your Rex theme.
- Markdown is laid out for reading. Press `m` to see the source.
- Log files open at the end and follow new lines.
- Parquet files show their first 200 rows.
- `/` searches every file below the folder with fzf, including hidden and git-ignored
  ones. It skips `node_modules`, `.git`, `target`, `.next`, `.turbo`, `.venv` and
  `__pycache__`.

**Database** shows the tables in a SQLite database, newest rows first.

- Press Enter on a `.sqlite` or `.db` file to open it. If you go straight to this view,
  it picks the largest database it finds in the folder.
- Press Enter on a row to read all of it, and `y` to copy it as JSON.
- Press `:` to run SQL. Results stop at 1,000 rows, and a query stops after about 15
  seconds.
- Empty and internal tables are hidden until you press `a`.

**Images** lists every JPEG, PNG, GIF and WebP below the folder, newest first.

The lists refresh about once a second, so changes made by other programs show up by
themselves.

## Keys

Press `?` in the app for this list. The mouse works too.

| Key | Does |
|---|---|
| `1` `2` `3` | Files, Database, Images |
| `j` `k` or `↑` `↓` | move, or scroll the right side |
| `h` `l` or `←` `→` | close and open folders, or scroll columns |
| `tab` | switch between the two sides |
| `enter` | open a folder, database, row or frame |
| `esc` | go back |
| `g` `G` `space` | first, last, half a page down |
| `/` | find files, or filter tables and images |
| `ctrl-p` | find files from any view |
| `-` | go up to the parent folder |
| `:` | run SQL |
| `n` `p` | next and previous page, or row |
| `a` | show empty and internal tables |
| `s` | sort files by name or newest |
| `m` | Markdown: formatted or source |
| `z` | give the right side the whole pane |
| `o` | open in the default app |
| `r` | reveal in Finder |
| `y` | copy the path, or the row as JSON |
| `q` | quit |

## Is it safe to point at my data?

rexfiles has no commands to edit, move or delete files. It opens databases read-only, so
`INSERT`, `UPDATE`, `DELETE` and `DROP` fail. The exception is SQL you type yourself:
`VACUUM INTO 'file'` still writes a copy of the database to a new file.

## With screenpipe

In a screenpipe folder, the third view is called Screenshots, and each one shows the app
and window it came from. Press Enter to open the matching database row, with the
screenshot and its text, including text that screenpipe stores in Parquet files.

If you don't use screenpipe, you can delete the `screenpipe_files` action and its
`rex.bind` line from `rexfiles.lua`.

## Uninstall

Remove the `require("rexfiles")` line from `~/.config/rex/init.lua`, then:

```sh
rm ~/.local/bin/rexfiles ~/.config/rex/rexfiles.lua
rex config reload
```

## Development

```sh
cargo run -- ~/some/folder
cargo test                   # needs fzf
```

| File | Holds |
|---|---|
| `src/main.rs` | app state, keys, mouse and background jobs |
| `src/data.rs` | reading files, SQLite, Parquet and images |
| `src/ui.rs` | drawing |
| `src/md.rs` | Markdown layout |
| `src/kitty.rs` | images in the terminal |
| `rexfiles.lua` | Rex shortcuts, and the rules that reopen it after a restart |

Rex panes can only be terminals today, so rexfiles is a terminal program. It draws images
with the [Kitty graphics protocol](https://sw.kovidgoyal.net/kitty/graphics-protocol/).

## License

[MIT](LICENSE)
