# shellcheck shell=bash disable=SC2034  # Callers read TE_CLIENT_CACHE_HIT.
# Source this file, then run: te_client_cached OPTIONS... -- COMMAND...
# OPTIONS describe one compilation; see scripts/native_client_cache.py.
# Only check-native-sdks.sh sets TE_SDK_CLIENT_CACHE. Without it, COMMAND just runs.
# After a hit, TE_CLIENT_CACHE_HIT is 1 and COMMAND did not run.
# Call this as a plain statement, so that errexit also applies inside COMMAND.
te_client_cached() {
    # COMMAND sees these locals through dynamic scope, so their names must not hide its own variables.
    local te_cache_options=() te_cache_key='' te_cache_helper
    while [[ $1 != -- ]]; do te_cache_options+=("$1"); shift; done
    shift
    TE_CLIENT_CACHE_HIT=0
    if [[ -z ${TE_SDK_CLIENT_CACHE:-} ]]; then
        "$@"
        return
    fi
    te_cache_helper=$(dirname "${BASH_SOURCE[0]}")/native_client_cache.py
    # A cache problem must never decide the result of a check.
    te_cache_key=$("${PYTHON:-python3}" -I -B "$te_cache_helper" "$TE_SDK_CLIENT_CACHE" key "${te_cache_options[@]}") ||
        te_cache_key=''
    if [[ -n $te_cache_key ]] && "${PYTHON:-python3}" -I -B "$te_cache_helper" "$TE_SDK_CLIENT_CACHE" \
        restore "$te_cache_key" "${te_cache_options[@]}"; then
        TE_CLIENT_CACHE_HIT=1
        return
    fi
    "$@"
    if [[ -n $te_cache_key ]]; then
        "${PYTHON:-python3}" -I -B "$te_cache_helper" "$TE_SDK_CLIENT_CACHE" \
            store "$te_cache_key" "${te_cache_options[@]}" || true
    fi
}
