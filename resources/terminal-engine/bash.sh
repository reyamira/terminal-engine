# SPDX-License-Identifier: MIT OR Apache-2.0
# Original implementation from public documentation; no integration source used.
# Bash startup, PS0 (Bash 4.4+), PROMPT_COMMAND, prompt expansion, and traps:
# https://www.gnu.org/software/bash/manual/html_node/Bash-Startup-Files.html
# https://www.gnu.org/software/bash/manual/html_node/Bash-Variables.html
# https://www.gnu.org/software/bash/manual/html_node/Controlling-the-Prompt.html
# https://www.gnu.org/software/bash/manual/html_node/Bourne-Shell-Builtins.html
# OSC 133 and OSC 7 protocol definitions (not implementation code):
# https://iterm2.com/documentation-escape-codes.html
# URI encoding: https://www.rfc-editor.org/rfc/rfc3986#section-2.1

# The launcher uses --rcfile, not --login, so reproduce Bash's startup order.
# Consume its private launch flag before any user startup code runs.
if [[ ${__terminal_engine_bash_loaded-} == 1 ]]; then
    unset ENGINE_LOGIN
    return
fi
__terminal_engine_bash_login=${ENGINE_LOGIN-0}
unset ENGINE_LOGIN
case $- in
    *i*) ;;
    *) unset __terminal_engine_bash_login; return ;;
esac
if (( BASH_VERSINFO[0] < 4 || (BASH_VERSINFO[0] == 4 && BASH_VERSINFO[1] < 4) )); then
    unset __terminal_engine_bash_login
    return
fi
__terminal_engine_bash_loaded=1
if [[ $__terminal_engine_bash_login == 1 ]]; then
    if [[ -r /etc/profile ]]; then
        builtin source /etc/profile
    fi
    for __terminal_engine_bash_profile in "$HOME/.bash_profile" "$HOME/.bash_login" "$HOME/.profile"; do
        if [[ -r $__terminal_engine_bash_profile ]]; then
            builtin source "$__terminal_engine_bash_profile"
            break
        fi
    done
    unset __terminal_engine_bash_profile
elif [[ -r $HOME/.bashrc ]]; then
    builtin source "$HOME/.bashrc"
fi
unset __terminal_engine_bash_login

# PS0 marks execution once per complete command line. It needs no DEBUG trap,
# history access, or command text. A zero-length assignment records expansion
# in the parent shell, so empty input does not produce a spurious completion.
# With `shopt -u promptvars`, keep that setting and omit the assignment:
# C still works, but D cannot track commands until prompt expansion is enabled.
__terminal_engine_bash_ps1_prefix='\[\e]133;A\a\]'
__terminal_engine_bash_ps1_suffix='\[\e]133;B\a\]'
__terminal_engine_bash_ps2_prefix='\[\e]133;A;k=c\a\]'
__terminal_engine_bash_ps0_suffix=$'\e]133;C\a'
# An installed systemd OSC 3008 pair already reports richer shell and command
# scopes. Leave its hooks in place; a second pair would nest every command twice.
__terminal_engine_bash_context=
__terminal_engine_bash_command_context=
__terminal_engine_bash_command_start=
if [[ ${PS0-} != *'$(__systemd_osc_context_ps0)'* ||
      " ${PROMPT_COMMAND[*]-} " != *' __systemd_osc_context_precmdline '* ]]; then
    __terminal_engine_bash_context="terminal-engine-bash-$$"
    __terminal_engine_bash_command_context="$__terminal_engine_bash_context-command"
    __terminal_engine_bash_command_start=$'\e]3008;start='"$__terminal_engine_bash_command_context"$';type=command\a'
    builtin printf '\e]3008;start=%s;type=shell;pid=%s;comm=bash\a' "$__terminal_engine_bash_context" "$$"
fi

__terminal_engine_bash_encode() {
    local LC_ALL=C value=$1 slash=$2 byte hex index
    __terminal_engine_bash_encoded=
    for (( index=0; index<${#value}; index++ )); do
        byte=${value:index:1}
        case $byte in
            [a-zA-Z0-9._~-]) __terminal_engine_bash_encoded+=$byte ;;
            /)
                if [[ $slash == / ]]; then
                    __terminal_engine_bash_encoded+=/
                else
                    __terminal_engine_bash_encoded+=%2F
                fi
                ;;
            *)
                builtin printf -v hex '%%%02X' "'$byte"
                __terminal_engine_bash_encoded+=$hex
                ;;
        esac
    done
}

__terminal_engine_bash_complete() {
    local status=${1-$?}
    if [[ ${__terminal_engine_bash_active+x} ]]; then
        unset __terminal_engine_bash_active
        builtin printf '\e]133;D;%s\a' "$status"
        if [[ -n $__terminal_engine_bash_command_context ]]; then
            builtin printf '\e]3008;end=%s;status=%s\a' "$__terminal_engine_bash_command_context" "$status"
        fi
    fi
    return "$status"
}

__terminal_engine_bash_exit() {
    local status=$?
    # No subsequent prompt will close the final systemd command or shell.
    if [[ -z $__terminal_engine_bash_context ]]; then
        if [[ ${systemd_osc_context_cmd_id-} =~ ^[0-9a-fA-F-]{36}$ ]]; then
            __terminal_engine_bash_command_context=$systemd_osc_context_cmd_id
        fi
        if [[ ${systemd_osc_context_shell_id-} =~ ^[0-9a-fA-F-]{36}$ ]]; then
            __terminal_engine_bash_context=$systemd_osc_context_shell_id
        fi
    fi
    __terminal_engine_bash_complete "$status" && :
    if [[ -n $__terminal_engine_bash_context ]]; then
        builtin printf '\e]3008;end=%s\a' "$__terminal_engine_bash_context"
    fi
    return "$status"
}

__terminal_engine_bash_prompt_begin() {
    __terminal_engine_bash_complete
    local status=$?
    # Restore the user's values before their prompt hooks run. If a command
    # replaced a prompt, retain its new value instead of restoring stale text.
    if [[ ${PS1-} == "${__terminal_engine_bash_wrapped_ps1-}" ]]; then
        PS1=${__terminal_engine_bash_original_ps1-}
    fi
    if [[ ${PS0-} == "${__terminal_engine_bash_wrapped_ps0-}" ]]; then
        PS0=${__terminal_engine_bash_original_ps0-}
    fi
    if [[ ${PS2-} == "${__terminal_engine_bash_wrapped_ps2-}" ]]; then
        PS2=${__terminal_engine_bash_original_ps2-}
    fi
    return "$status"
}

__terminal_engine_bash_prompt_end() {
    local status=$?
    # Encode bytes, not locale characters. Cache only the encoding, not reports.
    if [[ ${__terminal_engine_bash_last_pwd-} != "$PWD" || ${__terminal_engine_bash_last_host-} != "${HOSTNAME-}" ]]; then
        __terminal_engine_bash_encode "$PWD" /
        __terminal_engine_bash_cwd=$__terminal_engine_bash_encoded
        __terminal_engine_bash_encode "${HOSTNAME-}" ''
        __terminal_engine_bash_host=$__terminal_engine_bash_encoded
        __terminal_engine_bash_last_pwd=$PWD
        __terminal_engine_bash_last_host=${HOSTNAME-}
    fi
    builtin printf '\e]7;file://%s%s\a' "$__terminal_engine_bash_host" "$__terminal_engine_bash_cwd"

    __terminal_engine_bash_original_ps1=${PS1-}
    __terminal_engine_bash_original_ps0=${PS0-}
    __terminal_engine_bash_original_ps2=${PS2-}
    PS1=$__terminal_engine_bash_ps1_prefix${PS1-}$__terminal_engine_bash_ps1_suffix
    PS2=$__terminal_engine_bash_ps2_prefix${PS2-}$__terminal_engine_bash_ps1_suffix
    if builtin shopt -q promptvars; then
        PS0='${__terminal_engine_bash_active=}'${PS0-}$__terminal_engine_bash_command_start$__terminal_engine_bash_ps0_suffix
    else
        PS0=${PS0-}$__terminal_engine_bash_ps0_suffix
    fi
    __terminal_engine_bash_wrapped_ps1=$PS1
    __terminal_engine_bash_wrapped_ps0=$PS0
    __terminal_engine_bash_wrapped_ps2=$PS2
    return "$status"
}

# Keep native PROMPT_COMMAND execution: no eval wrapper, subshell, or changes to
# scalar/array form. Array hooks are native on Bash 5.1+; older Bash uses index 0.
# The AND lists preserve the incoming status without firing the user's ERR trap
# for our status-returning helpers. User hooks still run in their normal context.
if (( BASH_VERSINFO[0] > 5 || (BASH_VERSINFO[0] == 5 && BASH_VERSINFO[1] >= 1) )) &&
    [[ $(builtin declare -p PROMPT_COMMAND 2>/dev/null) == 'declare -a '* ]]; then
    PROMPT_COMMAND=('__terminal_engine_bash_prompt_begin && :' "${PROMPT_COMMAND[@]}" '__terminal_engine_bash_prompt_end && :')
else
    PROMPT_COMMAND=$'__terminal_engine_bash_prompt_begin && :\n'${PROMPT_COMMAND-}$'\n__terminal_engine_bash_prompt_end && :'
fi

# Also finish `exit` and EOF without replacing the user's EXIT action. trap -p
# supplies shell-quoted code; evaluate that quoting only, never command input.
__terminal_engine_bash_exit_definition=$(builtin trap -p EXIT)
__terminal_engine_bash_exit_action=
if [[ -n $__terminal_engine_bash_exit_definition ]]; then
    __terminal_engine_bash_exit_definition=${__terminal_engine_bash_exit_definition#trap -- }
    __terminal_engine_bash_exit_definition=${__terminal_engine_bash_exit_definition% EXIT}
    builtin eval "__terminal_engine_bash_exit_action=$__terminal_engine_bash_exit_definition"
fi
unset __terminal_engine_bash_exit_definition
builtin trap $'__terminal_engine_bash_exit && :\n'"$__terminal_engine_bash_exit_action" EXIT
