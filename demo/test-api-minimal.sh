#!/usr/bin/env bash
# Check the running REST/MCP server without editing the project.
set -euo pipefail
exec "$(dirname "$0")/test-api.sh" --minimal "$@"
