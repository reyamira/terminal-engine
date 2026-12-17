# SPDX-License-Identifier: MIT OR Apache-2.0
# Original implementation from the terminal-engine protocol requirements and:
# https://zsh.sourceforge.io/Doc/Release/Files.html#Startup_002fShutdown-Files
# https://zsh.sourceforge.io/Doc/Release/Functions.html#Hook-Functions
# https://zsh.sourceforge.io/Doc/Release/Prompt-Expansion.html#Visual-effects
# https://zsh.sourceforge.io/Doc/Release/Shell-Builtin-Commands.html
# https://zsh.sourceforge.io/Doc/Release/Options.html#Input_002fOutput

# Restore the user's startup directory before reading any user configuration.
# Zsh then reads the remaining startup files itself, in its normal order.
if (( ${+ENGINE_ZDOTDIR} )); then
    ZDOTDIR=$ENGINE_ZDOTDIR
else
    unset ZDOTDIR
fi
unset ENGINE_ZDOTDIR
if [[ -r ${ZDOTDIR-$HOME}/.zshenv ]]; then
    builtin source "${ZDOTDIR-$HOME}/.zshenv"
fi

[[ -o interactive ]] || return 0
(( ${+_terminal_engine_zsh_loaded} )) && return 0
typeset -g _terminal_engine_zsh_loaded=1
typeset -g _terminal_engine_zsh_context="terminal-engine-zsh-$$"
typeset -g _terminal_engine_zsh_command_context="$_terminal_engine_zsh_context-command"
builtin printf '\033]3008;start=%s;type=shell;pid=%s;comm=zsh\007' "$_terminal_engine_zsh_context" "$$"

# Keep private options local and retain the user's prompt and hook functions.
function _terminal_engine_zsh_cwd {
    builtin emulate -L zsh
    builtin setopt no_multibyte
    builtin local cwd=$PWD encoded='' byte hex
    builtin local -i index
    # Encode bytes, not Unicode code points. Only URI path-safe bytes survive.
    for (( index = 1; index <= ${#cwd}; ++index )); do
        byte=$cwd[index]
        case $byte in
            [a-zA-Z0-9/._~-]) encoded+=$byte ;;
            *) builtin printf -v hex '%%%02X' "'$byte"
               encoded+=$hex ;;
        esac
    done
    # An empty authority denotes this host and cannot contain control bytes.
    builtin printf '\033]7;file://%s\007' "$encoded"
}

function _terminal_engine_zsh_preexec {
    builtin emulate -L zsh
    # Give commands and the next user precmd hook the original prompt.
    PROMPT=${PROMPT%"$_terminal_engine_zsh_input_marker"}
    PROMPT2=${PROMPT2%"$_terminal_engine_zsh_input_marker"}
    PROMPT2=${PROMPT2#"$_terminal_engine_zsh_continuation_marker"}
    _terminal_engine_zsh_running=1
    # Never inspect or transmit the preexec command-text arguments.
    builtin printf '\033]3008;start=%s;type=command\007' "$_terminal_engine_zsh_command_context"
    builtin printf '\033]133;C\007'
    return 0
}

function _terminal_engine_zsh_finish {
    builtin local -i command_status=${1-$?}
    builtin emulate -L zsh
    if (( _terminal_engine_zsh_running )); then
        _terminal_engine_zsh_running=0
        builtin printf '\033]133;D;%d\007' "$command_status"
        builtin printf '\033]3008;end=%s;status=%d\007' "$_terminal_engine_zsh_command_context" "$command_status"
    fi
    return 0
}

function _terminal_engine_zsh_exit {
    builtin local -i command_status=$?
    builtin emulate -L zsh
    _terminal_engine_zsh_finish "$command_status"
    builtin printf '\033]3008;end=%s\007' "$_terminal_engine_zsh_context"
    return 0
}

function _terminal_engine_zsh_precmd {
    builtin local -i command_status=$?
    builtin local prompt_percent=off
    [[ -o prompt_percent ]] && prompt_percent=on
    builtin emulate -L zsh
    _terminal_engine_zsh_finish "$command_status"
    # Replace our previous suffix, but retain any prompt the user changed.
    PROMPT=${PROMPT%"$_terminal_engine_zsh_input_marker"}
    PROMPT2=${PROMPT2%"$_terminal_engine_zsh_input_marker"}
    PROMPT2=${PROMPT2#"$_terminal_engine_zsh_continuation_marker"}
    if [[ $prompt_percent == on ]]; then
        _terminal_engine_zsh_input_marker=$'%{\033]133;B\007%}'
        _terminal_engine_zsh_continuation_marker=$'%{\033]133;A;k=c\007%}'
    else
        _terminal_engine_zsh_input_marker=$'\033]133;B\007'
        _terminal_engine_zsh_continuation_marker=$'\033]133;A;k=c\007'
    fi
    PROMPT+=$_terminal_engine_zsh_input_marker
    PROMPT2=$_terminal_engine_zsh_continuation_marker${PROMPT2-}$_terminal_engine_zsh_input_marker
    _terminal_engine_zsh_cwd
    builtin printf '\033]133;A\007'
    return 0
}

typeset -gi _terminal_engine_zsh_running=0
typeset -g _terminal_engine_zsh_input_marker=''
typeset -g _terminal_engine_zsh_continuation_marker=''
# Hook arrays preserve direct user hooks and previously registered functions.
# Every hook returns success so it cannot suppress the user's later hooks.
typeset -ga precmd_functions preexec_functions zshexit_functions
precmd_functions+=(_terminal_engine_zsh_precmd)
preexec_functions+=(_terminal_engine_zsh_preexec)
zshexit_functions+=(_terminal_engine_zsh_exit)
