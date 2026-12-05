use super::*;
use crate::files::ProcessFileLock;
use serde_json::json;
use std::io::Read;
use std::os::fd::AsRawFd;
use std::os::unix::{net::UnixStream, process::CommandExt};
use std::process::Command;
use std::time::Duration;

fn cluster(count: usize) -> ClusterConfig {
    let shards: serde_json::Map<String, serde_json::Value> = (0..count).map(|index| (format!("Shard{index}"), json!({"settings":{"id":index+1,"name":format!("Shard{index}"),"is_master":index==0,"server_port":11000+index*2,"master_server_port":11001+index*2}}))).collect();
    ClusterConfig::from_value(json!({"settings":{"master_ip":"127.0.0.1"},"shards":shards}))
        .unwrap()
}

#[test]
fn allocation_unlocks_before_an_unrelated_child_executes() {
    let units = tempfile::tempdir().unwrap();
    let configuration = cluster(1);
    let allocation =
        PortAllocation::reserve(units.path(), 0, &configuration, &[], 43000..=43100).unwrap();
    let (lock_fd, owner_pid) = allocation._lock.raw_parts();
    let (mut parent, child) = UnixStream::pair().unwrap();
    parent
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let parent_fd = parent.as_raw_fd();
    let launched = std::thread::spawn(move || {
        let mut command = Command::new("/bin/true");
        // SAFETY: the callback only performs async-signal-safe descriptor
        // operations with valid inherited FDs and stack-local byte storage.
        unsafe {
            command.pre_exec(move || {
                libc::close(parent_fd);
                let lock_fd = libc::dup(lock_fd);
                if lock_fd < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                // Empty collections avoid allocation/deallocation after
                // fork; this Drop must leave the parent's lock in place.
                drop(PortAllocation {
                    _lock: ProcessFileLock::from_raw_parts(lock_fd, owner_pid),
                    mappings: Vec::new(),
                });
                let mut byte = 1_u8;
                if libc::write(child.as_raw_fd(), (&byte as *const u8).cast(), 1) != 1
                    || libc::read(child.as_raw_fd(), (&mut byte as *mut u8).cast(), 1) != 1
                {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        command.status().unwrap()
    });
    parent.read_exact(&mut [0]).unwrap();
    let parent_lock_intact =
        PortAllocation::reserve(units.path(), 0, &configuration, &[], 43000..=43100).is_err();
    drop(allocation);
    let next = PortAllocation::reserve(units.path(), 0, &configuration, &[], 43000..=43100);
    parent.write_all(&[1]).unwrap();
    assert!(launched.join().unwrap().success());
    assert!(
        parent_lock_intact,
        "child Drop released its parent's allocation lock"
    );
    assert!(next.is_ok(), "{:#}", next.err().unwrap());
}
#[test]
fn five_world_allocation_is_stable_and_excludes_other_rooms() {
    let root = tempfile::tempdir().unwrap();
    let units = tempfile::tempdir().unwrap();
    let first = PortAllocation::reserve(units.path(), 0, &cluster(5), &[], 42000..=42100).unwrap();
    assert_eq!(first.mappings.len(), 10);
    let mappings = first.mappings.clone();
    assert!(PortAllocation::reserve(units.path(), 1, &cluster(1), &[], 42000..=42100).is_err());
    let mut requested = mappings.clone();
    requested.reverse();
    let unit = ContainerUnit::for_cluster(
        "dst-000",
        root.path(),
        &cluster(5),
        DeploymentOptions {
            ports: requested,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(unit.options.ports, mappings);
    unit.save(units.path()).unwrap();
    drop(first);
    let retry = PortAllocation::reserve(units.path(), 0, &cluster(5), &[], 42000..=42100).unwrap();
    assert_eq!(retry.mappings, mappings);
    drop(retry);
    let next = PortAllocation::reserve(units.path(), 1, &cluster(2), &[], 42000..=42100).unwrap();
    assert!(
        next.mappings
            .iter()
            .all(|mapping| !mappings.iter().any(|old| old.host == mapping.host))
    );
}
#[test]
fn allocation_reads_dropin_ports_and_releases_unpublished_claims() {
    let root = tempfile::tempdir().unwrap();
    let units = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join(".dst-ports.json"),
        "unrelated historical port claims",
    )
    .unwrap();
    fs::write(
            units.path().join("other.container"),
            "[Container]\nImage=localhost/fixture\nExec=/bin/echo \\\n# continued argument\n    hello\nPublishPort=42100:12000/udp\n",
        )
        .unwrap();
    let dropin = units.path().join("other.container.d");
    fs::create_dir(&dropin).unwrap();
    fs::write(
            dropin.join("ports.conf"),
            "[Container]\nPublishPort=\nPublishPort=\"42101-42102:12001-12002/udp\"\nPublishPort=42000/udp\nPublishPort=127.0.0.1::42001-42002/udp\n",
        )
        .unwrap();
    fs::write(
        units.path().join("shared.pod"),
        "[Pod]\nPublishPort=42103:12003/udp\n",
    )
    .unwrap();
    let pod_dropin = units.path().join("shared.pod.d");
    fs::create_dir(&pod_dropin).unwrap();
    fs::write(
        pod_dropin.join("ports.conf"),
        "[Pod]\nPublishPort=421\\\n; continued port\n    04:12004/udp\n",
    )
    .unwrap();
    let config = cluster(1);
    let first = PortAllocation::reserve(units.path(), 0, &config, &[], 42100..=42110).unwrap();
    assert_eq!(
        first
            .mappings
            .iter()
            .map(|port| port.host)
            .collect::<Vec<_>>(),
        [42100, 42105]
    );
    let mappings = first.mappings.clone();
    drop(first);
    let retry = PortAllocation::reserve(units.path(), 1, &config, &[], 42100..=42110).unwrap();
    assert_eq!(retry.mappings, mappings);
    assert_eq!(
        fs::read_to_string(root.path().join(".dst-ports.json")).unwrap(),
        "unrelated historical port claims"
    );
    ContainerUnit::for_cluster(
        "dst-001",
        root.path(),
        &config,
        DeploymentOptions {
            ports: mappings,
            ..Default::default()
        },
    )
    .unwrap()
    .save(units.path())
    .unwrap();
    drop(retry);
    fs::create_dir(units.path().join("dst-001.container.d")).unwrap();
    fs::write(
        units.path().join("dst-001.container.d/ports.conf"),
        "[Container]\nPublishPort=42104:12000/udp\n",
    )
    .unwrap();
    assert!(
        PortAllocation::reserve(units.path(), 1, &config, &[], 42100..=42110)
            .err()
            .unwrap()
            .to_string()
            .contains("drop-in overrides managed ports")
    );
}

#[test]
fn partial_explicit_mappings_take_priority_before_allocating_or_reusing_ports() {
    let root = tempfile::tempdir().unwrap();
    let units = tempfile::tempdir().unwrap();
    let mut config = cluster(1).as_value();
    // Only the shard's effective master_port is occupied.
    config["settings"]["master_port"] = json!(11000);
    config["shards"]["Shard0"]["settings"]["master_port"] = json!(12010);
    let config = ClusterConfig::from_value(config).unwrap();
    let reserve = |host| {
        PortAllocation::reserve(
            units.path(),
            1,
            &config,
            &[PortMapping {
                host,
                container: 11001,
            }],
            42220..=42221,
        )
        .unwrap()
    };
    let first = reserve(42220);
    assert_eq!(
        (first.mappings[0].host, first.mappings[1].host),
        (42221, 42220)
    );
    ContainerUnit::for_cluster(
        "dst-001",
        root.path(),
        &config,
        DeploymentOptions {
            ports: first.mappings.clone(),
            ..Default::default()
        },
    )
    .unwrap()
    .save(units.path())
    .unwrap();
    drop(first);
    let edited = reserve(42221);
    assert_eq!(
        (edited.mappings[0].host, edited.mappings[1].host),
        (42220, 42221)
    );
}

#[test]
fn managed_units_require_their_service_name_and_shutdown_fields() {
    let root = tempfile::tempdir().unwrap();
    let units = tempfile::tempdir().unwrap();
    let unit = ContainerUnit::for_cluster(
        "dst-001",
        root.path(),
        &cluster(1),
        DeploymentOptions {
            ports: vec![
                PortMapping {
                    host: 43000,
                    container: 11000,
                },
                PortMapping {
                    host: 43001,
                    container: 11001,
                },
            ],
            ..Default::default()
        },
    )
    .unwrap();
    let current = unit.render().unwrap();
    let old = current
        .replace("StopSignal=SIGTERM\n", "")
        .replace("StopTimeout=540", "StopTimeout=360")
        .replace("TimeoutStopSec=600", "TimeoutStopSec=420");
    let path = units.path().join(unit.filename());
    fs::write(&path, &current).unwrap();
    assert_eq!(ContainerUnit::load(&path).unwrap(), unit);
    for source in [
        old.clone(),
        old.replace("StopTimeout=360", "StopTimeout=540"),
        current.replace("StopTimeout=540", "StopTimeout=360"),
        current.replace("TimeoutStopSec=600", "TimeoutStopSec=420"),
        current.replace("StopSignal=SIGTERM", "StopSignal=SIGINT"),
        current.replace("StopSignal=SIGTERM\n", ""),
        current.replace(
            "StopSignal=SIGTERM",
            "StopSignal=SIGTERM\nStopSignal=SIGTERM",
        ),
        current.replace("StopTimeout=540", "StopTimeout=540\nStopTimeout=540"),
        current.replace("TimeoutStopSec=600", "TimeoutStopSec=601"),
        current.replace("Environment=PODMAN_SYSTEMD_UNIT\n", ""),
        current.replace("43000:11000/udp", "43000:11000/tcp"),
    ] {
        fs::write(&path, &source).unwrap();
        assert!(ContainerUnit::load(&path).is_err());
        assert!(unit.save(units.path()).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), source);
    }
    fs::remove_file(&path).unwrap();
    for level in ["container.d", "dst-.container.d", "dst-001.container.d"] {
        let dropin = units.path().join(level);
        fs::create_dir(&dropin).unwrap();
        for (section, key, value) in [
            ("Container", "ServiceName", "renamed"),
            ("Container", "ServiceName", ""),
            ("Container", "ServiceName", "dst-001.service"),
            ("Container", "PublishPort", ""),
            ("Container", "PublishPort", "43002:11000/udp"),
            ("Container", "Environment", ""),
            (
                "Container",
                "Environment",
                "OTHER=up PODMAN_SYSTEMD_UNIT=wrong.service",
            ),
            (
                "Container",
                "Environment",
                "\"DST_SERVER_PUBLISHED_PORTS={}\"",
            ),
            ("Container", "StopSignal", "SIGINT"),
            ("Container", "StopTimeout", "360"),
            ("Service", "TimeoutStopSec", "420"),
            ("Service", "TimeoutSec", "60"),
            ("Service", "Restart", "always"),
            ("Service", "SuccessExitStatus", "8"),
            ("Service", "RestartForceExitStatus", "8"),
        ] {
            let override_path = dropin.join("stop.conf");
            fs::write(&override_path, format!("[{section}]\n{key}={value}\n")).unwrap();
            assert!(
                unit.save(units.path())
                    .unwrap_err()
                    .to_string()
                    .contains("drop-in overrides"),
                "{level} {key}"
            );
            assert!(!path.exists());
            fs::write(&path, &current).unwrap();
            assert!(ContainerUnit::load_for_room(&path, root.path()).is_err());
            assert!(unit.save(units.path()).is_err());
            fs::remove_file(&path).unwrap();
            fs::remove_file(override_path).unwrap();
        }
        fs::write(dropin.join("memory.conf"), "[Service]\nMemoryMax=4G\n").unwrap();
    }
    fs::write(
        units.path().join("container.d/10-stop.conf"),
        "[Container]\nStopTimeout=60\n",
    )
    .unwrap();
    fs::write(
        units.path().join("dst-001.container.d/10-stop.conf"),
        "[Container]\nStopTimeout=540\n",
    )
    .unwrap();
    fs::write(
        units.path().join("dst-.container.d/20-exit.conf"),
        "[Container]\nServiceName=renamed\n[Service]\nSuccessExitStatus=8\nRestart=always\n",
    )
    .unwrap();
    fs::write(
            units.path().join("dst-001.container.d/30-reset.conf"),
            "[Container]\nServiceName=\"dst-001\"\nContainerName=custom\nEnvironment=OTEL_RESOURCE_ATTRIBUTES=dst.cluster.name=local \"LABEL=a PODMAN_SYSTEMD_UNIT=b\" PODMAN_SYSTEMD_UNIT\n[Service]\nSuccessExitStatus=\nRestart=on-failure\nTimeoutSec=45\nTimeoutStopSec=600\n",
        )
        .unwrap();
    unit.save(units.path()).unwrap();
    assert_eq!(
        ContainerUnit::load_for_room(&path, root.path()).unwrap(),
        unit
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), current);
    fs::write(
        &path,
        current.replace("TimeoutStopSec=600", "TimeoutStopSec=30"),
    )
    .unwrap();
    ContainerUnit::check_service(&path, root.path(), ServiceCheck::Stop).unwrap();
    let last = units.path().join("dst-001.container.d/40-timeout.conf");
    fs::write(&last, "[Service]\nTimeoutSec=30\n").unwrap();
    let error = ContainerUnit::check_service(&path, root.path(), ServiceCheck::Stop).unwrap_err();
    assert!(error.to_string().contains("Service.TimeoutStopSec"));
    assert!(error.to_string().contains(last.to_str().unwrap()));
}

#[test]
fn native_quadlet_roundtrip_conflicts_and_literal_expansions() {
    let root = tempfile::tempdir().unwrap();
    let units = tempfile::tempdir().unwrap();
    let config = cluster(5);
    let allocation = PortAllocation::reserve(units.path(), 1, &config, &[], 42200..=42300).unwrap();
    let mut options = DeploymentOptions {
        ports: allocation.mappings.clone(),
        ..Default::default()
    };
    options
        .environment
        .insert("SPECIAL".into(), "a b %n $HOME \\ \"中\"".into());
    let unit = ContainerUnit::for_cluster(
        "dst-001",
        root.path().join("space %n $x \\ 中"),
        &config,
        options,
    )
    .unwrap();
    let path = unit.save(units.path()).unwrap();
    assert_eq!(ContainerUnit::load(&path).unwrap(), unit);
    let rendered = unit.render().unwrap();
    assert!(rendered.contains("Restart=on-failure\n"));
    let prevent = "RestartPreventExitStatus=78\n";
    assert!(rendered.contains(prevent));
    std::fs::write(&path, rendered.replace(prevent, "")).unwrap();
    assert_eq!(ContainerUnit::load(&path).unwrap(), unit);
    unit.save(units.path()).unwrap();
    assert!(!rendered.contains("SuccessExitStatus="));
    assert!(!rendered.contains("RestartForceExitStatus="));
    let generator = Path::new("/usr/lib/systemd/system-generators/podman-system-generator");
    if generator.exists() {
        for (name, image) in [("dst-001", DEFAULT_IMAGE), ("dst-002", BETA_IMAGE)] {
            let units = tempfile::tempdir().unwrap();
            let mut options = unit.options.clone();
            options.image = image.into();
            if image != DEFAULT_IMAGE {
                options.environment.insert(
                    "OTEL_RESOURCE_ATTRIBUTES".into(),
                    "dst.cluster.name=explicit-name".into(),
                );
            }
            let channel =
                ContainerUnit::for_cluster(name, &unit.cluster, &config, options).unwrap();
            let path = channel.save(units.path()).unwrap();
            assert_eq!(ContainerUnit::load(path).unwrap(), channel);
            let output = std::process::Command::new(generator)
                .arg("--dryrun")
                .env("QUADLET_UNIT_DIRS", units.path())
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let service = String::from_utf8(output.stdout).unwrap();
            let volume = volume_escape(unit.cluster.to_str().unwrap())
                .replace('\\', "\\\\")
                .replace(' ', "\\x20");
            assert!(
                service.contains(&format!("-v \"{volume}:/cluster\"")),
                "{service}"
            );
            assert!(service.contains("--stop-timeout 540"));
            assert!(service.contains("--stop-signal SIGTERM"));
            assert!(service.contains("--init"));
            assert!(service.contains("--tz local"));
            assert!(service.contains("--log-driver passthrough"));
            assert!(service.contains("TimeoutStopSec=600"));
            assert!(service.contains("rm -v -f -i"));
            assert!(service.contains("Restart=on-failure"));
            assert!(service.contains("--label io.containers.autoupdate=registry"));
            assert!(service.contains("--pull never"));
            assert!(service.contains(image));
            assert!(service.contains(&format!("---{name}.service---")));
            assert!(service.contains("Environment=PODMAN_SYSTEMD_UNIT=%n\n"));
            assert!(service.contains("--env PODMAN_SYSTEMD_UNIT "));
            if image != DEFAULT_IMAGE {
                assert!(
                    service
                        .contains("--env OTEL_RESOURCE_ATTRIBUTES=dst.cluster.name=explicit-name")
                );
            }
        }
    }
    let dropin = units.path().join("dst-.container.d");
    fs::create_dir(&dropin).unwrap();
    fs::write(dropin.join("limits.conf"), "[Service]\nMemoryMax=4G\n").unwrap();
    unit.save(units.path()).unwrap();
    fs::write(
        dropin.join("image.conf"),
        "[Container]\nImage=another/image\n",
    )
    .unwrap();
    let mut updated = unit.clone();
    updated.options.image = "example/image:v2".into();
    assert!(updated.save(units.path()).is_err());
    fs::write(
        units.path().join("dst-002.container"),
        "[Container]\nImage=foreign\n",
    )
    .unwrap();
    updated.name = "dst-002".into();
    assert!(updated.save(units.path()).is_err());
}
