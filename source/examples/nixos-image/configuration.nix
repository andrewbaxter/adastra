{ ... }:
{
  system.stateVersion = "26.05";
  services.nginx.enable = true;
  services.nginx.virtualHosts.default.locations."/".return = "200 'Hello from NixOS'";
  networking.firewall.allowedTCPPorts = [ 80 ];
}
