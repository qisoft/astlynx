[(throw_statement) (throw_expression)] @effect.error
((member_access_expression) @model.time (#any-of? @model.time "DateTime.Now" "DateTime.UtcNow" "DateTimeOffset.UtcNow"))
([(postfix_unary_expression) (prefix_unary_expression)] @effect.mutation.increment (#match? @effect.mutation.increment "(\\+\\+|--)"))
(assignment_expression operator: "=") @effect.mutation.assign
