local greet = require("lib/greet")
local vault = require("@dreams/vault")

return {
  main = function(input)
    local text = greet.hello(input.name or "world")
    vault.put("demo/hello.md", { content = text })
    return { wrote = "demo/hello.md", text = text }
  end,
}
