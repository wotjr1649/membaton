# 0066 Numbered sentences: Intent

A summary can lose what the user laid down. The runs of [0065](../0065-host-text-in-summaries/spec.md) showed it with `gpt-6-luna`: a rule that stood inside a request was missing once the agent had carried the request out. The program could not tell, because the model alone decides which rules it lists, and a rule left unlisted leaves no trace. The instruction had also grown to rules that can be read against each other: "a rule stays when it is carried out" beside "write nothing that the code shows".

The owner wants this mended at the root, with a leaner instruction, for both hosts alike ([U321](../../specs/decisions.md#u321)):

- The program numbers every sentence of the user and the model answers every number, so a missing answer is seen.
- The instruction says what is needed and no more. It shows the skeleton of the answer and no examples of results. Each section of the answer has one meaning, one order and one place in the database ([U322](../../specs/decisions.md#u322)).
- What the user laid down is written once: the program makes the entries of `agreed` from the answers to the numbers, and keeps the user's own sentence beside each.
- A number that stays unanswered is asked once more and then kept in the user's words, marked as to be confirmed ([U323](../../specs/decisions.md#u323)).
- A paid measurement shows whether it is better ([U324](../../specs/decisions.md#u324)).

Not in this change without the owner's word: a paid run beyond U324, a real call to an API, a release, the update of the owner's PC, a deletion, another default model or effort; and, as changes of their own, a rule of the user shown again when a later request touches it, and the start list of old decisions.
