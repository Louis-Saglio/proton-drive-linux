#!/usr/bin/env bash
# Mechanical guard of the project's Rust conventions (CLAUDE.md), run by `./gate.sh`.
#
# Counts, in production code (`crates/*/src`, without the items under `#[cfg(test)]`):
#   - `Result<…, String>`: an error is a dedicated type, never a string;
#   - `.unwrap()` / `.expect(` not covered by a `#[expect(clippy::unwrap_used` or
#     `clippy::expect_used, reason = …)]` (clippy already refuses them; this counter says it
#     again without depending on the lint configuration);
#   - `pub fn` / `pub(crate) fn` that take a `bool`: an `enum` says what `true` means.
# Each counter must stay at its limit (0); each deviation is printed with its file:line.
#
# This is a line-by-line count, not a parser: it relies on the shape `cargo fmt` gives the code
# (the gate checks the formatting before running this script). An item under `#[cfg(test)]` ends
# at the first `}` line of the same indentation, or on its own line if it ends with `;`. An
# `#[expect(…)]` covers the item or statement that follows it, up to the first line of the same
# indentation (or less) that ends with `}` or `;`.
set -euo pipefail
cd "$(dirname "$0")"

MAX_STRING_ERRORS=0
MAX_UNCOVERED_UNWRAPS=0
MAX_PUB_BOOL_PARAMETERS=0

STRING_ERROR='Result<.*, *String>'
PUB_FN='^pub(\(crate\))? (const )?fn '
BOOL_PARAMETER=': *bool([,)]|$)'

string_errors=()
uncovered_unwraps=()
pub_bool_parameters=()

while IFS= read -r file; do
    number=0
    skip_indent=-1       # >= 0: inside a test item, until its end
    skip_pending=false   # true: the `#[cfg(test)]` line has just been read
    cover_indent=-1      # >= 0: an `#[expect(…unwrap/expect…)]` covers the current item
    cover_pending=false  # true: the `#[expect(` attribute is open, not closed yet
    cover_attribute_lines=""
    signature=""         # signature of a `pub fn` being read, over several lines
    signature_line=0
    while IFS= read -r line; do
        number=$((number + 1))
        trimmed=${line#"${line%%[![:space:]]*}"}
        # Inline, not in a function called with `$(…)`: that forks a subshell for each of the
        # ~55,000 lines, ~25 times slower.
        indent=$((${#line} - ${#trimmed}))

        # Test items: skipped whole.
        if [[ $skip_indent -ge 0 ]]; then
            if $skip_pending; then
                skip_pending=false
                if [[ $trimmed == \#\[* ]]; then
                    skip_pending=true # another attribute before the item
                elif [[ $trimmed == *';' ]]; then
                    skip_indent=-1
                fi
            elif [[ $indent -eq $skip_indent && $trimmed == '}'* ]]; then
                skip_indent=-1
            fi
            continue
        fi
        if [[ $trimmed == '#[cfg(test)]' ]]; then
            skip_indent=$indent
            skip_pending=true
            continue
        fi

        # Coverage by `#[expect(clippy::unwrap_used | clippy::expect_used, reason = …)]`.
        if [[ $trimmed == '#[expect('* ]]; then
            cover_pending=true
            cover_attribute_lines=""
            attribute_indent=$indent
        fi
        if $cover_pending; then
            cover_attribute_lines+="$trimmed"
            if [[ $trimmed == *')]' ]]; then
                cover_pending=false
                if [[ $cover_attribute_lines == *clippy::unwrap_used* \
                    || $cover_attribute_lines == *clippy::expect_used* ]]; then
                    cover_indent=$attribute_indent
                fi
            fi
            continue
        fi

        # Comments: neither code nor signature.
        if [[ $trimmed == '//'* ]]; then
            continue
        fi

        if [[ $line =~ $STRING_ERROR ]]; then
            string_errors+=("$file:$number: $trimmed")
        fi

        if [[ $line == *'.unwrap()'* || $line == *'.expect('* ]] && [[ $cover_indent -lt 0 ]]; then
            uncovered_unwraps+=("$file:$number: $trimmed")
        fi
        if [[ $cover_indent -ge 0 && $indent -le $cover_indent ]] \
            && [[ $trimmed == *'}' || $trimmed == *';' ]]; then
            cover_indent=-1
        fi

        # Signature of a public function, read up to its body (or its `;` in a trait).
        if [[ -z $signature && $trimmed =~ $PUB_FN ]]; then
            signature_line=$number
        fi
        if [[ $signature_line -gt 0 ]]; then
            signature+=" $trimmed"
            if [[ $trimmed == *'{' || $trimmed == *';' || $trimmed == *'}' ]]; then
                parameters=${signature#*(}
                parameters=${parameters%%) ->*}
                parameters=${parameters%%) \{*}
                parameters=${parameters%%) where*}
                if [[ $parameters =~ $BOOL_PARAMETER ]]; then
                    pub_bool_parameters+=("$file:$signature_line:$signature")
                fi
                signature=""
                signature_line=0
            fi
        fi
    done <"$file"
done < <(find crates/*/src -name '*.rs' | sort)

status=0
report() {
    local label=$1 limit=$2
    shift 2
    local count=$#
    printf '%s: %d (limit %d)\n' "$label" "$count" "$limit"
    if [[ $count -gt 0 ]]; then
        printf '  %s\n' "$@"
    fi
    if [[ $count -gt $limit ]]; then
        status=1
    fi
}
report 'Result<…, String>' "$MAX_STRING_ERRORS" "${string_errors[@]}"
report '.unwrap()/.expect( without #[expect]' "$MAX_UNCOVERED_UNWRAPS" "${uncovered_unwraps[@]}"
report 'pub fn taking a bool' "$MAX_PUB_BOOL_PARAMETERS" "${pub_bool_parameters[@]}"
exit $status
