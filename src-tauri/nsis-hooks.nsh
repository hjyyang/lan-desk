!macro NSIS_HOOK_POSTINSTALL
  ; 安装或在线升级完成后静默写入全网络域 (专用/公用/域) 防火墙放行规则（若非管理员权限则静默忽略，交由程序启动提权时自动补齐）
  nsExec::Exec 'netsh advfirewall firewall delete rule name="LAN Desk Setup TCP"'
  Pop $0
  nsExec::Exec 'netsh advfirewall firewall add rule name="LAN Desk Setup TCP" dir=in action=allow protocol=TCP program="$INSTDIR\${MAINBINARYNAME}.exe" enable=yes profile=any'
  Pop $0
  nsExec::Exec 'netsh advfirewall firewall delete rule name="LAN Desk Setup UDP"'
  Pop $0
  nsExec::Exec 'netsh advfirewall firewall add rule name="LAN Desk Setup UDP" dir=in action=allow protocol=UDP program="$INSTDIR\${MAINBINARYNAME}.exe" enable=yes profile=any'
  Pop $0
  nsExec::Exec 'netsh advfirewall firewall delete rule name="LAN Desk Discovery (UDP 41234)"'
  Pop $0
  nsExec::Exec 'netsh advfirewall firewall add rule name="LAN Desk Discovery (UDP 41234)" dir=in action=allow protocol=UDP localport=41234 enable=yes profile=any'
  Pop $0
  nsExec::Exec 'netsh advfirewall firewall delete rule name="LAN Desk Service (TCP 41235-41245)"'
  Pop $0
  nsExec::Exec 'netsh advfirewall firewall add rule name="LAN Desk Service (TCP 41235-41245)" dir=in action=allow protocol=TCP localport=41235-41245 enable=yes profile=any'
  Pop $0
!macroend

!macro NSIS_HOOK_POSTUNINSTALL
  ; 仅在用户彻底卸载（非在线升级覆盖）时清理安装器创建的防火墙规则
  ${If} $UpdateMode <> 1
    nsExec::Exec 'netsh advfirewall firewall delete rule name="LAN Desk Setup TCP"'
    Pop $0
    nsExec::Exec 'netsh advfirewall firewall delete rule name="LAN Desk Setup UDP"'
    Pop $0
    nsExec::Exec 'netsh advfirewall firewall delete rule name="LAN Desk Discovery (UDP 41234)"'
    Pop $0
    nsExec::Exec 'netsh advfirewall firewall delete rule name="LAN Desk Service (TCP 41235-41245)"'
    Pop $0
  ${EndIf}
!macroend
