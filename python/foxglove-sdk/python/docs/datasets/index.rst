Datasets
========

The ``foxglove.datasets`` modules load a version of a Foxglove dataset for model training.
:py:mod:`foxglove.datasets.torch` returns a PyTorch dataset, and
:py:mod:`foxglove.datasets.ray` returns a Ray Data dataset. Both stream the topics you select and
call a function you provide to turn each episode's messages into samples.
:py:mod:`foxglove.datasets.video` decodes H.264 video into RGB frames.
:py:mod:`foxglove.datasets` defines what the two readers share: the episode reader that your
function receives, dataset splits, and access to recordings in your own object storage.

.. _datasets-quickstart:

Quickstart
----------

Install the SDK with the ``torch`` and ``video`` extras, and set the ``FOXGLOVE_API_TOKEN``
environment variable to an API key:

.. code-block:: bash

   pip install 'foxglove-sdk[torch,video]>=0.31'

This script connects to Foxglove, lists the versions of a dataset, reads a committed version, and
takes one batch of video frames from the ``/camera`` topic:

.. code-block:: python

   import os

   from foxglove.client import Client
   from foxglove.datasets.torch import read_dataset
   from foxglove.datasets.video import decode_h264
   from torch.utils.data import DataLoader

   client = Client(token=os.environ["FOXGLOVE_API_TOKEN"])
   versions = client.get_dataset_versions(dataset_id="dset_123")
   committed = [v for v in versions.items if v["committed_at"]]

   ds = read_dataset("dset_123",
                     version=committed[0]["version_number"],
                     topics=["/camera"], read_episode=decode_h264)
   batch = next(iter(DataLoader(ds, batch_size=8)))

``batch["image"]`` is a ``uint8`` tensor of frames shaped ``[8, H, W, 3]``.

The `dataset-training example
<https://github.com/foxglove/foxglove-sdk/tree/main/python/foxglove-sdk-examples/dataset-training>`__
is a complete script for PyTorch and Ray. The product docs have a `training how-to
<https://docs.foxglove.dev/docs/data/datasets/training>`__.

In a notebook, DataLoader workers that start with the ``spawn`` or ``forkserver`` method cannot
load a ``read_episode`` function that is defined in a notebook cell, and iteration raises a
``RuntimeError`` that says a DataLoader worker exited unexpectedly. The default method is ``spawn``
on macOS and Windows, and ``forkserver`` on Linux in Python 3.14 and later. Define the function in
a module and import it, or keep ``num_workers=0``.

Align camera frames with state and actions
------------------------------------------

Use ``read_samples`` to draw individual frames from a committed dataset version.
For example, a grasping policy can use a front-camera image, the latest joint
position within 50 milliseconds, and the next 16 recorded commands:

.. code-block:: python

   from datetime import timedelta

   from foxglove.datasets.samples import CameraFrames, Latest, Next
   from foxglove.datasets.torch import read_samples
   from torch.utils.data import DataLoader

   samples = read_samples(
       "dset_123",
       version=3,
       anchor=CameraFrames("/camera/front"),
       fields={
           "joints": Latest("/joint_states", field="position",
                            max_age=timedelta(milliseconds=50)),
           "actions": Next("/actions", field="command", count=16),
       },
       shuffle=True,
       seed=42,
   )
   loader = DataLoader(samples, batch_size=64)
   for epoch in range(3):
       samples.set_epoch(epoch)
       for batch in loader:
           train_step(batch["image"], batch["joints"], batch["actions"])

Each anchor is a decoded H.264 frame. Alignment uses message log time. A state
at exactly the frame time is eligible. Actions start strictly after the frame
time and keep their recorded spacing. Frames with stale or missing state or
fewer than 16 subsequent actions in the same episode are skipped.

With a committed version, the same seed and epoch reproduce the order of
eligible frames. Leave ``DataLoader`` shuffling off: the dataset already shuffles
individual samples across episodes.

Each rank scans and decodes the selected episodes to count eligible frames
before the first batch. For each batch, the reader fetches the field streams
again for each requested episode and decodes its camera stream through the last
requested frame. For a sequential pass through long recordings, pass the same
rules to the streaming reader instead:

.. code-block:: python

   from foxglove.datasets.samples import SampleSpec
   from foxglove.datasets.torch import read_dataset

   spec = SampleSpec(
       CameraFrames("/camera/front"),
       {"actions": Next("/actions", field="command", count=16)},
   )
   stream = read_dataset("dset_123", version=3, topics=spec.topics, read_episode=spec)

Filtering episodes and topics
-----------------------------

Pass ``properties_query`` to :py:func:`foxglove.datasets.torch.read_dataset` or
:py:func:`foxglove.datasets.ray.read_dataset` to filter episodes on the server by custom
properties before downloading any MCAP data, alongside ``topics`` to stream only the topics
your model needs:

.. code-block:: python

   from foxglove.datasets.torch import read_dataset
   from foxglove.datasets.video import decode_h264

   ds = read_dataset(
       "dset_123",
       version=2,
       topics=["/camera/front"],
       properties_query="weather:rain object_class:bicycle",
       read_episode=decode_h264,
   )

``properties_query`` takes space-separated ``key:value`` terms and returns episodes matching
every term. Use the same argument with :py:func:`foxglove.datasets.ray.read_dataset` and
:py:func:`foxglove.datasets.inspect_splits`.

Install
-------

The modules require Python 3.10 or later. Install the extra for each module you use:

.. code-block:: bash

   # foxglove.datasets.torch
   pip install 'foxglove-sdk[torch]>=0.31'
   # foxglove.datasets.ray
   pip install 'foxglove-sdk[ray]>=0.31'
   # foxglove.datasets.video, with torch or ray
   pip install 'foxglove-sdk[torch,video]>=0.31'

Install the ``video`` extra together with ``torch`` or ``ray``. The video decoder reads the
episodes that those modules supply.

Reference
---------

For guides on building datasets and training with them, see the `Datasets documentation
<https://docs.foxglove.dev/docs/data/datasets>`__.

Every function and class is documented in the :doc:`API Reference <../api/index>`, which also
covers the dataset and episode methods of the :doc:`foxglove-client package <../api/client>`.
The REST API reference is at https://docs.foxglove.dev/api.
