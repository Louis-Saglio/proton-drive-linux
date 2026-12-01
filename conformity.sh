#!/usr/bin/env bash
# Garde-fou mécanique du skill `rust-developer` (ticket 025), lancé par `./gate.sh`.
#
# Compte, dans le code de production (`crates/*/src`, sans les éléments sous `#[cfg(test)]`) :
#   - les `Result<…, String>` : une erreur est un type dédié, jamais une chaîne ;
#   - les `.unwrap()` / `.expect(` qui ne sont pas couverts par un `#[expect(clippy::unwrap_used`
#     ou `clippy::expect_used, reason = …)]` (clippy les refuse déjà ; ce compteur le redit
#     sans dépendre de la configuration des lints) ;
#   - les `pub fn` / `pub(crate) fn` qui prennent un `bool` : un `enum` dit ce que `true` veut dire.
# Chaque compteur doit rester à sa limite (0) ; chaque écart est affiché avec son fichier:ligne.
#
# C'est un relevé ligne à ligne, pas un analyseur : il s'appuie sur la forme que `cargo fmt` donne
# au code (la gate formate avant de lancer ce script). Un élément sous `#[cfg(test)]` finit à la
# première ligne `}` de même indentation, ou à sa propre ligne s'il se termine par `;`. Un
# `#[expect(…)]` couvre l'élément ou l'instruction qui le suit, jusqu'à la première ligne de même
# indentation (ou moins) qui se termine par `}` ou `;`.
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

indentation_of() {
    local line=$1
    local stripped=${line#"${line%%[![:space:]]*}"}
    echo $((${#line} - ${#stripped}))
}

while IFS= read -r file; do
    number=0
    skip_indent=-1       # >= 0 : on est dans un élément de test, jusqu'à sa fin
    skip_pending=false   # vrai : la ligne `#[cfg(test)]` vient d'être lue
    cover_indent=-1      # >= 0 : un `#[expect(…unwrap/expect…)]` couvre l'élément en cours
    cover_pending=false  # vrai : l'attribut `#[expect(` est ouvert, pas encore refermé
    cover_attribute_lines=""
    signature=""         # signature d'une `pub fn` en cours de lecture, sur plusieurs lignes
    signature_line=0
    while IFS= read -r line; do
        number=$((number + 1))
        indent=$(indentation_of "$line")
        trimmed=${line#"${line%%[![:space:]]*}"}

        # Éléments de test : sautés en entier.
        if [[ $skip_indent -ge 0 ]]; then
            if $skip_pending; then
                skip_pending=false
                if [[ $trimmed == \#\[* ]]; then
                    skip_pending=true # un autre attribut avant l'élément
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

        # Couverture par `#[expect(clippy::unwrap_used | clippy::expect_used, reason = …)]`.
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

        # Commentaires : ni code ni signature.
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

        # Signature d'une fonction publique, lue jusqu'à son corps (ou son `;` dans un trait).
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
    printf '%s : %d (limite %d)\n' "$label" "$count" "$limit"
    if [[ $count -gt 0 ]]; then
        printf '  %s\n' "$@"
    fi
    if [[ $count -gt $limit ]]; then
        status=1
    fi
}
report 'Result<…, String>' "$MAX_STRING_ERRORS" "${string_errors[@]}"
report '.unwrap()/.expect( sans #[expect]' "$MAX_UNCOVERED_UNWRAPS" "${uncovered_unwraps[@]}"
report 'pub fn qui prend un bool' "$MAX_PUB_BOOL_PARAMETERS" "${pub_bool_parameters[@]}"
exit $status
