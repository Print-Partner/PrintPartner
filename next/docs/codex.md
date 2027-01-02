# Use Print Partner in Codex

The optional plugin runs on the same Linux x86-64 desktop as Print Partner. It works with the local workshop. It never opens the database or connects to printers. Leave network sharing off.

## Connect a workshop

1. Install the plugin from the preview kit if it is not already installed. From the kit directory, run the following commands.

   ```sh
   codex plugin marketplace add "$PWD/print-partner-local"
   codex plugin add print-partner@print-partner-local
   codex plugin list --marketplace print-partner-local --json
   ```

2. Open the Linux preview, sign in as the owner and choose **Settings → Codex → Connect Codex**. No API key or Google account is needed.
3. Start a fresh local Codex session. Select **Print Partner**. Try “Which build needs attention next?” or “Compare these rows with my Kestrel CoreXY draft and show the differences.”
4. To stop access, choose **Settings → Codex → Disconnect Codex**, sign out of the approving session or quit the desktop. Hiding the window can leave the workshop running. After reconnecting or switching workshops, begin a new Codex session.

### Try it with the example build

Choose **Try the example** in an empty workshop. Paste this table into Codex with the comparison request.

```csv
Part,Quantity,Color
Motor mount,2,
Motor mount,1,
Cable saddle,6,Accent
Missing,1,
```

The two motor rows combine into three copies. The last row has no matching model. Ask Codex to propose **only the cable saddle change**. Open **Settings → Review proposals** in Print Partner. The proposed plan has 26 copies, up from 24. Review the part and its role. Choose **Dismiss** to leave everything unchanged, or **Review and apply → Apply proposal** to save the draft. Check the plan separately before accepting it. The two new copies start open.

## Access and limits

The desktop grants access to processes running as your Linux user. Only enable it on a trusted login. The plugin can read builds and their briefs, enabled order details, requirements, outstanding copies, plan estimates, stock, saved printer profiles and the queue. Codex may send requested records to its model. Use only the sheet columns you need. Text in a sheet or note is data.

The desktop checks Linux peer credentials before handing the local client a temporary bearer key through an abstract Unix socket. The client calls the existing authenticated `/mcp` endpoint on the desktop's bound IPv4 loopback port. It disables proxies, redirects and automatic retries. The grant stays in memory and requires the approving owner session. Only one workshop per Linux login and network namespace can grant access at a time. A client that used a previous grant refuses to switch silently.

The plugin offers nine read tools and four proposals. You can propose selected sheet rows, a rename, a note or new checklist items. The server checks the reviewed sheet against the current plan and version, rejects partial combined counts and stores only the proposed draft. A different assistant key cannot approve or dismiss the plugin's pending proposals. If a reply is lost, check **Review proposals** before repeating the request.

## Build and verify

Use a recent Codex CLI with local plugin support, Python 3 with PyYAML, bubblewrap and the [browser prerequisites](../README.md#engineering-and-evidence). Run from the Next directory. Use a new output directory outside `/tmp` and `/run`, which the test replaces with private filesystems.

```sh
cargo build --locked --release --bins
out=$(mktemp -d "$HOME/pp-codex.XXXXXXXX")
bin="${CARGO_TARGET_DIR:-target}/release"
python3 tools/plugin.py "$bin/pp-codex" "$out"
PP_BINARY="$bin/printpartner-next" PP_TEST_CODEX="$out/print-partner-local" \
  PP_EVIDENCE="$out/evidence" bash tools/verify-codex.sh
```

The verifier runs a fresh desktop and installs the plugin into a temporary Codex profile with external networking disabled. It exercises the actual Codex app server, all 13 tools, pending proposals, owner decisions, disconnection and sign-out without a model turn. The standalone archive contains one plugin. The local marketplace lives beside it.

To remove the optional client, run `codex plugin remove print-partner@print-partner-local` and then `codex plugin marketplace remove print-partner-local`. Disconnect in Print Partner as well. Removing the plugin leaves the workshop intact.
