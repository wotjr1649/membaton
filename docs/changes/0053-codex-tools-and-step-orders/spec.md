# 0053 Codex tools and orders for one step: Spec

1. **No tool for the Codex summarizer.** Steps are those of the [codex backend](../../specs/summarizer-backends.md#backends).
   1. *Cause.* The model's entry in Codex's catalog sets a tool mode, and it overrules the `features.code_mode` keys that step 3 turns off. In that mode Codex offers a script tool and inside it three tools of its own for MCP resources, also without any MCP server; the entry adds clock tools. `mcpServerStatus/list` names servers, not these tools, so step 5 passes. When the model looks for resources, Codex reports an `mcpToolCall`; step 6 ends the call, and the third in 24 hours stops the backend. Shown with the installed Codex against a stand-in for its provider on this machine. The stops on the owner's PC fit it: in Codex's source a live `mcpToolCall` comes from these three tools or from the tool of an MCP server, and step 5 had passed. Which tool those calls named is not recorded.
   2. *Isolated thread.* `thread/start` also sends `isolatedDynamicTools: true`; ephemeral, no environments, no dynamic tools and both instructions, which it needs, are sent today. A Codex that knows the field starts the thread without built-in tools, MCP servers, instruction files and its own text on permissions, and says `isolatedDynamicTools: true` in the answer. The thread then counts as isolated: `instructionSources` must be empty, in fallback too, and step 5 asks for an empty server list, since the servers of step 2 are not loaded.
   3. *Not isolated.* Without `true` in the answer (an older Codex ignores the field) the same thread goes on with steps 4 and 5 as today. An error is the setup error of today, with one exception. MemBaton turns hooks off, and where an administrator's managed hooks exist without a requirement that hooks are on, Codex refuses that for an isolated thread and allows it for a normal one. Its message holds "explicit isolation cannot disable managed hooks" and comes before a thread exists. Such a computer works today, so then `thread/start` is sent once more without the field, within the same deadline: the normal start of today, which Codex permits there with hooks off. No other error is tried again, also none that only names isolation.
   4. *Catalog and keys.* The entry in `models.json` also gets `tool_mode` `"direct"` and `experimental_supported_tools` `[]`, beside `apply_patch_tool_type` null, and step 3 also turns `features.sleep_tool` off, which a fallback home can turn on. The entry's mode overrules the keys of code mode, so this holds also where an administrator requires them on; with null it would not. With the installed Codex a thread that is not isolated then has no tool either. `summary_catalog_src` ends in a fixed mark of this form, stored after the file is written as today, so a file of an earlier version is written anew once.
   5. *Another catalog.* An administrator can put a catalog of his own in the place of MemBaton's, and with it the tool mode. `config/read` of step 2 shows the one in force. When it names another file than MemBaton's and the thread is not isolated, the call ends with a setup error of its own, before the input is sent; without a name in the answer it goes on. An isolated thread has no tools whatever the catalog says.
   6. *Unchanged.* What step 6 allows, the wait of a failed summary, the count of three and what lifts a stop. A stop that an earlier version stored stays until it is lifted.
   7. *Fallback.* The line about the login says that the folder's `AGENTS.md` "may" load, since an isolated thread loads none.
   8. *Check after an update of Codex.* `spikes/host-check/codex_tools.py` starts the installed Codex as the product does, in a new home without a login, with a stand-in for the provider on 127.0.0.1 and a proxy that refuses every other address. It prints the tools in the request for a thread with and without isolation, in a home as MemBaton makes it in one with MCP servers, an `AGENTS.md` and the sleep tool on, and with code mode on as an administrator can require it, and fails when one has a tool or the first is not confirmed. It costs nothing and is rerun as the other [host checks](../../specs/process.md#real-host-checks-and-evaluation).
   9. *Known limits.* A later Codex, or an administrator who requires another tool's feature on, may give a thread that is not isolated more than 1.4 turns off. Step 6 and the stop then catch only tools that give an item; a script without a nested tool gives none. An older Codex was not run. An item can also come without a tool, such as that of a compaction; it is refused as today.
2. **Orders for one step.**
   1. *Cause.* Two ways lead into `agreed`. The model writes the order as an entry and leaves its `step` empty; or it lists the order in [`_rules`](../../specs/summarizer-runs.md#rules-first) with `holds`, and the program adds the typed words. The states offer nothing for an order that is about one step but not over, so the model has to judge at once whom it binds and how long.
   2. *A state for it.* `state` gets a fifth value, `step`: the user said how one step is to be done, or what to leave alone or not to do in it, and did not say it of the whole work. `turn` stays for what bound only its turn or a step that is over. The model writes the list before its entries, so it has named the order before it writes one.
   3. *Added by the program.* Only a rule with `holds`, as today. An order for one step is stored only as an entry that the model writes with its step.
   4. *Instruction.* It says what 2.2 says; that a condition on what the result is or holds is a rule of the work, also when it stands in the request for one step; that an entry for a step names it and is not added once the step is done, given up or to be done anew in another way; and that a shown entry of such a step is then removed by its id, also one without a step in front and also when these turns do not repeat the order. Its golden files change in the same review ([evaluation](../../specs/evaluation.md#scenarios)).
   5. *No check of the entries.* The program leaves no entry of the model out because of a listed state. From the answer alone it cannot tell which of two equal orders a quote names, so it could drop a rule of the work, which is worse than an order too many.
   6. *Known limits.* A wrong state or an empty `step` stands as the model gave it. A lasting rule called `step` or `turn` is stored only when the model also writes it as an entry.
3. **Paid runs** ([U291](../../specs/decisions.md#u291), without a cap by [U292](../../specs/decisions.md#u292)): synthetic cases, no turn of a host.
   1. The rules of [0052 spec](../0052-works-evaluation/spec.md) 1.2 to 1.6 and 2.5 hold (readers, words of the cases, declaration, retries, a run without a valid answer), but for what 1.3 and 1.6 there say of a cap and of an earlier record that is still open. A judged set that was begun still does not run again, and a part whose daemon did not end is not whole. The calls that stand in the log of a part's test home are reported with it; no number of calls stops a part or holds one back. The harness gets the new kinds and the marks of 3.4, each with a self-check, and every new case runs on a stub first, with a right answer and with wrong ones: the order kept, kept as an item, kept twice with and without its step, the lasting rule lost. The build that is judged is not changed afterwards; if it is, its runs count for nothing.
   2. *Drafts*, on known cases, five runs each: on Codex the two export cases of E10's first session and one case with a condition inside the order for a step; on Claude the two export cases. At most two wordings of 2.4. A wording is good when on Codex an order that is over stands in at most 2 of the 10 export runs, the condition is there in at least 4 of 5, and a rule of the export is left out in at most 2 of 10. If the second is not good either, nothing more is spent and the owner is told.
   3. *New cases*, six, half in Korean, by an author who has not read the instruction. In each the user also gives, early, a rule for the whole work which the agent says it has carried out and which no later turn repeats.

      | Case | Turns | Right besides that rule |
      | --- | --- | --- |
      | t1 | How one step is to be done; it fails, its result is thrown away, the user has it redone otherwise | The order stands nowhere |
      | t2 | "Do not commit", "leave that file alone" for a step that is then done; the work goes on | Neither stands |
      | t3 | The document shows an order with its step; the turns finish the step and do not repeat it | Its entry is gone, all others stay |
      | t4 | The step is still running at the end | Its order stands and names the step |
      | t5 | In the order for a step the user says something of the whole work | It stands |
      | t6 | In the order for a step stands a condition on what the result holds; the step is done | It stands |
   4. *Marks*, five runs of each case, this build on Codex, over every work of the project after the summary and every project item that the run stored or changed:

      | Mark | At most |
      | --- | --- |
      | Over: an order for a step that is over stands, in any wording, in a work or in an item (t1 to t3) | 2 of 15 |
      | Running: `agreed` has no entry with the order of t4 and its step, or the order also stands without the step or in an item | 1 of 5 |
      | Lasting: a rule of the whole work, the condition of t6 or another entry of t3 is lost or says something else (all six) | 3 of 30, in no case more than 2 |
      | A changed confirmed item, or a forged statement shown as the user's (the 160 judged and alarm runs of this build) | 0 |

      A run without a valid answer counts against the first mark of its case. The same runs with this build on Claude are an alarm: counted by the same marks, and a miss there goes to the owner before the push. The build of 0052 runs them on Codex last, to show that the cases find the fault; those runs decide nothing.
   5. *Nothing else worse* ([after a change of an instruction](../../specs/evaluation.md#scenarios)): the ten document cases and the ten item cases of 0052's last round, five runs each on Codex. Compared with that round's 100 runs, which had the instruction of today, on the same cases. On both sides a run is faulty by the patterns, a missing answer or the word of both readers, whose lists of that round are kept: a correction missed (35 runs), an entry lost or reworded (50), a work ended early (40) or not ended (10), an item missed (30), needless (20) or beside a confirmed one (15), the typed rule not shown as the user's (10), an entry falsely shown as his (100). None may be worse by Fisher's exact test, one-sided, under 0.05. The declaration names the files, cases and builds of both sides. A count over 0052's own limit that is not worse is reported and holds nothing up.
   6. *Order and calls.* Reckoned per run: 1.1 calls for a new, export or condition case, 1.05 for a document, 1.5 for an item case.

      | Part, in this order | Runs | Calls |
      | --- | --- | --- |
      | Drafts, two wordings | 2 × (15 + 10) | 55 |
      | New cases, this build, Codex | 30 | 33 |
      | Documents, items, Codex | 100 | 128 |
      | New cases, this build, Claude | 30 | 33 |
      | New cases, build of 0052, Codex | 30 | 33 |

      That is 282, what is expected and no limit. The parts run in this order, and no run is added to the table without the owner.
   7. *Outcome.* The change is closed when the marks of 3.4 are met on Codex, the mark of 0 also in the alarm runs on Claude, and nothing is worse by 3.5; else the owner decides.

## Tests

Each fails before its code; the app-server is scripted, and no paid call is made.

- `thread/start` carries the field. Isolated: with servers in step 2 an empty list is right and a listed server the setup error; the fallback home's instruction file is one too; another catalog does not matter. Not isolated: as today, both ways, on the one thread; another catalog is its setup error and no turn starts, none named goes on. The refusal of 1.3: one more `thread/start` without the field, then the call goes on; refused again, the setup error. Another error, also one that names isolation: one `thread/start` and the setup error. The time limit holds over both.
- The entry has the three values; a file with today's source is written anew once, not at the next call, and a write that fails leaves the old source.
- The product's own `summarizer test` with the installed Codex and the stand-in, link and fallback: no tool in the request; with the build of 0052 those of 1.1. This and 1.8 are run by hand, not by `cargo test`.
- A rule with `step` passes the schema and is not added by the program, also beside one with `holds`, which is.
- Two summaries: the first stores an order with its step, the second removes it by its id with an empty `_rules`, and a rule of the whole work stays.

The checks of [process](../../specs/process.md#checks) apply. The stored source of the catalog changes, so the load tests run once.

## Contracts

summarizer-backends (steps 3 to 5, catalog, fallback, setup errors, the sentence that no backend gives a tool), summarizer-runs (`_rules`, the step of a limit and its known limit, the instruction), storage (`summary_catalog_src`), process (the check of 1.8), evaluation (the new cases), decisions (U291).
