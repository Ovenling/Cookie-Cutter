_cookie_cutter() {
  local cur="${COMP_WORDS[COMP_CWORD]}"
  local notification_options='--notifications --no-notifications --notification-timeout-ms --copy-notifications --no-copy-notifications --copy-notification-title --copy-notification-body --copy-notification-timeout-ms --save-notifications --no-save-notifications --save-notification-title --save-notification-body --save-notification-timeout-ms'
  if (( COMP_CWORD == 1 )); then
    COMPREPLY=( $(compgen -W "capture cancel status reload config help --file $notification_options" -- "$cur") )
  elif [[ "${COMP_WORDS[1]}" == capture ]]; then
    COMPREPLY=( $(compgen -W "--wait $notification_options" -- "$cur") )
  elif [[ "${COMP_WORDS[1]}" == --* ]]; then
    COMPREPLY=( $(compgen -W "--file $notification_options" -- "$cur") )
  elif [[ "${COMP_WORDS[1]}" == status ]]; then
    COMPREPLY=( $(compgen -W '--json --verbose' -- "$cur") )
  elif [[ "${COMP_WORDS[1]}" == config ]]; then
    COMPREPLY=( $(compgen -W 'check' -- "$cur") )
  fi
}
complete -F _cookie_cutter cookie-cutter
