//! The virtual machine's lifetimes, as types.
//!
//! * [`VirtualMachine`] -- one AS/400 you name and keep: the machine directory, with its
//!   declaration, its DASD images and the service processor's store.
//! * [`Chassis`] -- one run of it, from power applied to the chassis until the process ends: what
//!   stays powered whether or not the processor is.  In standby ([`Chassis::wait`]) it is all
//!   there is.  The instance, serialized, is its session ([`Session`]): the directory
//!   `sessions/<stamp>/` of the machine's, which the run writes its logs and its control files
//!   into from the start.
//! * [`Ipl`] -- one span of the processor's power within a run: the machine, its main store,
//!   its bus and the placed image's environment.  It borrows the chassis while the processor
//!   has power and lets it go when the IPL ends ([`Ipl::end`]); [`Ipl::iml`] -- the IML, the
//!   licensed internal code loaded into main store -- builds the next, and [`Ipl::execute`]
//!   runs it until it ends ([`End`]).

mod chassis;
mod operator;
pub(crate) mod stations;

use std::path::{Path, PathBuf};

use crate::assets::{self, MachineDirError};
use crate::config::{ChassisConfig, IplSelection};
use crate::feed::WindowMode;
use crate::media::Media;
use crate::panel::ScreenText;
use crate::session::Session;
use solstice_media::profile;

pub use crate::system::{Asked, End, Ends, Ipl, StopInfo};
pub use chassis::*;
pub use operator::IplPanel;
pub use stations::StationCalls;
pub(crate) use operator::{PanelMachine, PanelRefusal};

/// One AS/400 you name and keep: the machine directory -- its declaration, its DASD images,
/// the service processor's store -- which outlives every run of it.
pub struct VirtualMachine {
    /// The machine directory, as it was named.
    pub directory: PathBuf,
    /// What the directory declares the machine to be.
    pub declaration: ChassisConfig,
}

impl VirtualMachine {
    /// The machine the directory `directory` is: its declaration, read and checked.
    pub fn open(directory: &Path) -> Result<VirtualMachine, MachineDirError> {
        let declaration = assets::load_chassis(&directory.display().to_string())?;
        Ok(VirtualMachine { directory: directory.to_path_buf(), declaration })
    }

    /// A machine whose declaration is already read (a boot's flags may have changed it for
    /// this run).
    pub fn declared(directory: &Path, declaration: ChassisConfig) -> VirtualMachine {
        VirtualMachine { directory: directory.to_path_buf(), declaration }
    }

    /// Power is applied to the chassis: a run begins, logging into `session`, and everything
    /// that is up whether or not the processor has power comes up -- the service processor,
    /// with its control panel where `boot` puts it (the keylock's position and the IPL type);
    /// a listener for each display station; the front panel, its window as `window_mode`
    /// says; the drives, holding the media `boot` names (`medium` the disc, resolved).  No
    /// IPL has started.  `origin` is the command line, for the banner.
    ///
    /// A run that cannot begin -- a port this host cannot bind, a declaration whose units do
    /// not resolve -- has ended, with the refusal in its STOP block.
    pub fn plug_in(self, session: Session, origin: &str, boot: &IplSelection, media: Media, window_mode: WindowMode) -> Result<Chassis, Ended> {
        let look = match ScreenText::from_profile(profile::default()) {
            Ok(look) => look,
            Err(e) => return Err(Ended::refused(session, e.into())),
        };
        let mut chassis = Chassis::new(self.declaration, session, origin, look);
        chassis.directory = self.directory;
        chassis.service_processor().declare_panel(Some(boot.keylock.code()), Some(boot.ipl_type.code()));
        chassis.keep_panel();
        match chassis.start(boot, media, window_mode) {
            Ok(()) => Ok(chassis),
            Err(why) => Err(chassis.refused(why)),
        }
    }
}
