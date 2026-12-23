{ pnixPackages }:
{
  config,
  lib,
  pkgs,
  ...
}:
let
  inherit (lib)
    mkEnableOption
    mkOption
    mkIf
    types
    ;
  cfg = config.services.pnix-evald;
  package = pnixPackages.${pkgs.stdenv.hostPlatform.system}.pnix-evald;
  unit = user: "pnix-evald-${user}";

  instance = types.submodule {
    options = {
      environment = mkOption {
        type = types.attrsOf types.str;
        default = { };
        description = "Environment of this user's evaluator. It must give the evaluator the Nix settings the user's own commands get, such as the same NIX_USER_CONF_FILES contents: an evaluator answers no caller whose settings differ from its own.";
      };
      serviceConfig = mkOption {
        type = types.attrsOf types.unspecified;
        default = { };
        description = "Further systemd settings for this user's evaluator, such as a LoadCredential for the file its NIX_USER_CONF_FILES names.";
      };
    };
  };
in
{
  options.services.pnix-evald = {
    enable = mkEnableOption "resident pnix evaluators that systemd starts on demand, one per listed user, so commands run by services and CI jobs reach one that is already warm";
    users = mkOption {
      type = types.attrsOf instance;
      default.root = { };
      description = "The users that get an evaluator, listening on /run/pnix-evald/<user>.sock.";
    };
    idleExit = mkOption {
      type = types.ints.unsigned;
      default = 60;
      description = "Seconds after its last answer at which an evaluator exits, 0 to exit with each answer. While it stays, an evaluation after an edit reuses what is unchanged; when it is gone, the memory is free and that evaluation starts cold. systemd starts it again on the next request. Answers are kept on disk, so a fresh evaluator still reuses them.";
    };
    maxResidentMiB = mkOption {
      type = types.nullOr types.ints.positive;
      default = null;
      description = "Resident size above which an evaluator collects garbage once it has answered, returning freed memory to the system, and exits if what it still holds is above it too. Null: a quarter of the machine's memory, between 2 and 4 GiB.";
    };
    memoryMax = mkOption {
      type = types.str;
      default = "6G";
      description = "Hard memory limit of each evaluator (systemd MemoryMax), for one evaluation that grows past maxResidentMiB.";
    };
  };

  config = mkIf cfg.enable {
    systemd.sockets = lib.mapAttrs' (
      user: _:
      lib.nameValuePair (unit user) {
        description = "pnix's resident evaluator for ${user}";
        wantedBy = [ "sockets.target" ];
        socketConfig = {
          ListenStream = "/run/pnix-evald/${user}.sock";
          SocketUser = user;
          SocketMode = "0600";
          DirectoryMode = "0755";
        };
      }
    ) cfg.users;

    systemd.services = lib.mapAttrs' (
      user: instance:
      lib.nameValuePair (unit user) {
        description = "pnix's resident evaluator for ${user}";
        requires = [ "${unit user}.socket" ];
        environment = {
          PNIX_EVALD_IDLE_EXIT = toString cfg.idleExit;
          PNIX_EVALD_CACHE = "/var/cache/pnix-evald-${user}";
          HOME = config.users.users.${user}.home or "/var/empty";
        }
        // lib.optionalAttrs (cfg.maxResidentMiB != null) {
          PNIX_EVALD_MAX_RESIDENT_MIB = toString cfg.maxResidentMiB;
        }
        // instance.environment;
        serviceConfig = {
          User = user;
          ExecStart = "${lib.getExe' package "pnix-evald"} serve /run/pnix-evald/${user}.sock";
          MemoryMax = cfg.memoryMax;
          CacheDirectory = "pnix-evald-${user}";
          Restart = "on-failure";
        }
        // instance.serviceConfig;
      }
    ) cfg.users;
  };
}
