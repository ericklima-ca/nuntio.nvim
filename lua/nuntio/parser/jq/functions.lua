-- Argument and output semantics are deliberately limited to structurally safe forms.
return {
  map = { argument = "values", output = "map" },
  map_values = { argument = "values" },
  select = { argument = "identity", output = "identity" },
  sort_by = { argument = "elements", output = "identity" },
  unique_by = { argument = "elements", output = "identity" },
  group_by = { argument = "elements", output = "groups" },
  min_by = { argument = "elements", output = "elements" },
  max_by = { argument = "elements", output = "elements" },
  any = { argument = "elements" },
  all = { argument = "elements" },
}
