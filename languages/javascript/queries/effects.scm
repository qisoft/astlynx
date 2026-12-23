(update_expression) @effect.mutation.increment
(augmented_assignment_expression) @effect.mutation.compound
(assignment_expression) @effect.mutation.assign
(throw_statement) @effect.error
(unary_expression operator: "delete") @effect.mutation.delete
