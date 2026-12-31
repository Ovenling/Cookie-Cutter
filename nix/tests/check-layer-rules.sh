#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
results=$(mktemp -d)
trap 'rm -rf "$results"' EXIT
nix eval --impure --json --file nix/tests/layer-rules.nix checks
nix eval --impure --raw --file nix/tests/layer-rules.nix lua > "$results/hyprland.lua"
nix eval --impure --raw --file nix/tests/layer-rules.nix mangoConfig > "$results/mango.conf"
luac -p "$results/hyprland.lua"
lua - "$results/hyprland.lua" <<'LUA'
local rules = {}
hl = {
  general = function(_) end,
  layer_rule = function(rule) table.insert(rules, rule) end,
}
dofile(arg[1])
assert(#rules == 2, "expected exactly two Cookie Cutter layer rules")
local expected = {
  ["^cookie-cutter-egui-canvas$"] = true,
  ["^cookie-cutter-editor$"] = true,
}
local names = {}
for _, rule in ipairs(rules) do
  assert(expected[rule.match.namespace], "unexpected or duplicate layer namespace")
  expected[rule.match.namespace] = nil
  assert(rule.no_anim == true, "layer animation must be disabled")
  assert(type(rule.name) == "string" and not names[rule.name], "rule names must be unique")
  names[rule.name] = true
end
LUA
mango -c "$results/mango.conf" -p
printf '\nCookie Cutter layer-rule evaluation, Lua, and Mango checks passed.\n'
