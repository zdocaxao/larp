# Shader replacement audit

Compare two extracted LARP shader-replacement directories and optionally their play logs. The tool is read-only and uses only the standard library. Supported versions start at Python 3.11.

Example PowerShell invocation:

    py -3 tools/shader_replacement_audit/shader_replacement_audit.py OLD\bin\shader-replace NEW\bin\shader-replace --old-log OLD\bin\play.log --new-log NEW\bin\play.log

Example Linux invocation:

    python3 tools/shader_replacement_audit/shader_replacement_audit.py "$OLD/bin/shader-replace" "$NEW/bin/shader-replace" --old-log "$OLD/bin/play.log" --new-log "$NEW/bin/play.log"

The default report lists added, removed, and content-changed files with SHA-256 hashes and byte sizes. It also shows sidecar counts and the latest shader replacement and static sampler summaries from each supplied log. Use `--verbose` to list unpaired paths or `--json` to get the full report as JSON.

The tool pairs a `.dxil` file with an `.interface` file when their relative paths match after removing the extension and folding case. If either side has multiple matches, all files for that key remain unpaired. The report preserves the original spelling.

Only some replacements require a sidecar, so missing sidecars are informational. The tool reads prebuilt packages without running shader translation.

Run the standalone test suite from the repository root before submitting changes to this tool. CI does not run it automatically.

    python3 -m unittest discover -s tools/shader_replacement_audit -t tools -p 'test_*.py' -v
