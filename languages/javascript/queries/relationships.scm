(class_heritage) @implementation
((call_expression function: (member_expression property: (property_identifier) @ignore)
  arguments: (arguments . (identifier) @callback))
  (#any-of? @ignore "map" "flatMap" "forEach" "filter" "reduce" "some" "every" "find" "then" "catch" "finally"))
((call_expression function: [(identifier) @ignore (member_expression) @ignore]
  arguments: (arguments . (identifier) @callback))
  (#any-of? @ignore "useEffect" "useLayoutEffect" "useMemo" "useCallback" "React.useEffect" "React.useLayoutEffect" "React.useMemo" "React.useCallback"))
(lexical_declaration "const" (variable_declarator name: (identifier) @receiver
  value: (object (pair key: (property_identifier) @injection value: (identifier) @original))))
(lexical_declaration "const" (variable_declarator name: (identifier) @receiver
  value: (object (shorthand_property_identifier) @injection)))
(formal_parameters (assignment_pattern left: (identifier) @injection right: (identifier) @original))
