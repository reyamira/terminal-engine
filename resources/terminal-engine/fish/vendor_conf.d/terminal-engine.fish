# SPDX-License-Identifier: MIT OR Apache-2.0
# Original implementation using Fish's documented events:
# https://fishshell.com/docs/current/language.html#event-handlers
# OSC 3008 reports contain scope metadata only, never command-line arguments.

status is-interactive; or return
set -q __terminal_engine_fish_loaded; and return
set --global __terminal_engine_fish_loaded 1
set --global __terminal_engine_fish_context terminal-engine-fish-$fish_pid
set --global __terminal_engine_fish_command_context $__terminal_engine_fish_context-command
printf '\e]3008;start=%s;type=shell;pid=%s;comm=fish\a' $__terminal_engine_fish_context $fish_pid

function __terminal_engine_fish_preexec --on-event fish_preexec
    set --global __terminal_engine_fish_running 1
    set --erase --global __terminal_engine_fish_status
    printf '\e]3008;start=%s;type=command\a' $__terminal_engine_fish_command_context
end

function __terminal_engine_fish_finish --argument-names command_status
    if set -q __terminal_engine_fish_running
        set --erase --global __terminal_engine_fish_running
        if set -q argv[1]
            printf '\e]3008;end=%s;status=%s\a' $__terminal_engine_fish_command_context $command_status
        else
            printf '\e]3008;end=%s\a' $__terminal_engine_fish_command_context
        end
        set --erase --global __terminal_engine_fish_status
    end
end

function __terminal_engine_fish_postexec --on-event fish_postexec --on-event fish_posterror
    set --global __terminal_engine_fish_status $status
end

# Handler order is unspecified. Close at the next prompt, after all postexec
# handlers and native command-end markers, rather than racing another handler.
function __terminal_engine_fish_prompt --on-event fish_prompt
    if set -q __terminal_engine_fish_status
        __terminal_engine_fish_finish $__terminal_engine_fish_status
    else
        __terminal_engine_fish_finish
    end
end

function __terminal_engine_fish_exit --on-event fish_exit
    set --local command_status $status
    __terminal_engine_fish_finish $command_status
    printf '\e]3008;end=%s\a' $__terminal_engine_fish_context
end
